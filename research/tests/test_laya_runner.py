"""Fixtures only: synthetic JSONL and sidecars, fake tokenizer, agent and trainer."""

import hashlib
import json
import socket
import subprocess
import sys
import types
from dataclasses import dataclass
from pathlib import Path

import pytest

import kaggle_laya_finetune as recipe
import laya_dataset
import laya_runner as runner

DATASET_ID = "synthetic-dataset"
HEAD = 40  # tokens the fake question head takes, closing [SEP] included


@pytest.fixture(autouse=True)
def no_network(monkeypatch):
    def refuse(*args, **kwargs):
        raise AssertionError("tests must not use the network")

    monkeypatch.setattr(socket.socket, "connect", refuse)


class FakeEncoder:
    head_max_len = 192
    max_positions = 8192

    def __init__(self, model_dir=None):
        pass

    def room(self, max_len, head_max_len):
        return max_len - HEAD

    def count(self, state):
        return len(state.split())


class FakeAgent:
    device = "cpu"
    dtype = "torch.float32"
    cpu_fallback_count = 0
    extra_tokens = 0

    def __init__(self, p_win=0.25, truncated=False):
        self.p_win, self.truncated, self.calls = p_win, truncated, []
        self.after = {}  # call number -> runtime attributes that change during that forward

    def predict_batch(self, states, questions, max_len):
        self.calls.append((states, questions, max_len))
        self.__dict__.update(self.after.get(len(self.calls), {}))
        tokens = len(states[0].split()) + self.extra_tokens
        return [
            {
                "answers": {"outcome": {"probabilities": {"win": self.p_win}}},
                "usage": {
                    "truncated": self.truncated,
                    "state_tokens_dropped": 0,
                    "input_tokens": max_len - (max_len - HEAD) + tokens,
                },
            }
        ]


def write_role(jsonl_dir: Path, fold: int, role: str, states: list[str], **row_edits) -> None:
    jsonl_dir.mkdir(parents=True, exist_ok=True)
    cases = [
        {
            "state": state,
            "questions": {"outcome": runner.QUESTION},
            "expected": {"outcome": "unsellable"},
        }
        for state in states
    ]
    jsonl = jsonl_dir / f"fold_{fold}_{role}.jsonl"
    jsonl.write_text("".join(json.dumps(c, sort_keys=True) + "\n" for c in cases))
    identity = {"dataset_id": DATASET_ID, "fold": fold, "role": role}
    rows = [
        {
            **identity,
            "row_id": 100 - i,  # sidecar order is decision time, not row id
            "state_sha256": hashlib.sha256(state.encode()).hexdigest(),
            "label": "unsellable",
            "net_bnb": -0.5,
        }
        for i, state in enumerate(states)
    ]
    for index, edit in row_edits.items():
        rows[int(index[1:])].update(edit)
    jsonl.with_suffix(".sidecar.json").write_text(
        json.dumps(
            {
                **identity,
                "jsonl_sha256": hashlib.sha256(jsonl.read_bytes()).hexdigest(),
                "rows": rows,
            }
        )
    )


def write_corpus(jsonl_dir: Path, words: int = 100) -> Path:
    for fold in runner.FOLDS:
        for role in runner.ROLES:
            states = [f"{fold} {role} {i} " + "w " * words for i in range(2)]
            write_role(jsonl_dir, fold, role, states)
    return jsonl_dir


def write_checkpoint(path: Path, max_len: int = 640) -> Path:
    for name, text in {
        "rl_agent_config.json": json.dumps({"max_len": max_len, "temperature": [1, 1, 1]}),
        "model.safetensors": "weights",
        "tokenizer/tokenizer.json": "{}",
        "encoder/config.json": "{}",
    }.items():
        (path / name).parent.mkdir(parents=True, exist_ok=True)
        (path / name).write_text(text)
    return path


def write_manifest(path: Path, model_dir: Path, **extra) -> Path:
    manifest = {
        "revision": runner.MODEL_REVISION,
        "files": runner.checkpoint_hashes(model_dir),
        **extra,
    }
    path.write_text(json.dumps(manifest))
    return path


def write_numeric(path: Path, drop: str = "", **edits) -> Path:
    report = {
        "protocol": "H4 v2",
        "dataset_id": DATASET_ID,
        "decision": "numeric passed, scores pending",
        "gate": {"decision": "ready for dry-run", "failures": []},
        "fallback_trigger": None,
        "numeric_buy_pairs_lt_30": [],
        "paper_replay_candidate": False,
        **edits,
    }
    report.pop(drop, None)
    path.write_text(json.dumps(report))
    return path


def write_base(path: Path) -> Path:
    """A base checkpoint as ``manifest`` leaves it: tokenizer config already normalised."""
    write_checkpoint(path)
    (path / "tokenizer" / "tokenizer_config.json").write_text("fixed")
    return path


@pytest.fixture
def study(tmp_path, monkeypatch):
    jsonl = write_corpus(tmp_path / "jsonl")
    base = write_checkpoint(tmp_path / "base")
    agent = FakeAgent()
    devices = []
    monkeypatch.setattr(runner, "LayaEncoder", FakeEncoder)
    monkeypatch.setattr(
        runner, "load_agent", lambda model_dir, device: devices.append(device) or agent
    )
    return types.SimpleNamespace(
        jsonl=jsonl,
        base=base,
        manifest=write_manifest(tmp_path / "base.manifest.json", base),
        scores=tmp_path / "scores",
        agent=agent,
        devices=devices,
        numeric=write_numeric(tmp_path / "numeric.json"),
        tmp=tmp_path,
    )


def score(study, tag="zero_shot", model=None, manifest=None, fold=1, **device):
    return runner.score_fold(
        study.jsonl,
        model or study.base,
        manifest or study.manifest,
        fold,
        tag,
        study.scores,
        study.numeric,
        **device,
    )


def cli(study, command, *extra):
    args = [command, "--jsonl-dir", str(study.jsonl), "--model-dir", str(study.base)]
    args += ["--manifest", str(study.manifest), "--numeric-report", str(study.numeric)]
    return runner.main([*args, *extra])


def test_frozen_constants_match_the_dataset_builder_and_the_recipe():
    assert runner.QUESTION == laya_dataset.QUESTION
    assert runner.QUESTION_ID == laya_dataset.QUESTION_ID
    for name in ("LAYA_VERSION", "MODEL_REPO", "MODEL_REVISION", "CHECKPOINT_PATTERNS"):
        assert getattr(recipe, name) == getattr(runner, name)
    micro, accum = recipe.BATCHES[0]
    assert {**recipe.TRAIN, "micro_batch": micro, "grad_accum": accum} == runner.TRAIN


# --- lengths ------------------------------------------------------------------------------


@pytest.mark.parametrize(("words", "max_len"), [(600, 640), (601, 768), (728, 768)])
def test_max_len_is_640_and_raises_to_768_only_on_overflow(words, max_len):
    plan = runner.plan_lengths(FakeEncoder(), ["short", "w " * words])
    assert (plan.max_len, plan.longest_state_tokens) == (max_len, words)
    assert plan.longest_sequence == HEAD + words


def test_length_plan_fails_beyond_768_on_truncation_or_without_support():
    with pytest.raises(runner.RunnerError, match="does not fit"):
        runner.plan_lengths(FakeEncoder(), ["w " * 729])

    class CappedHead(FakeEncoder):
        def room(self, max_len, head_max_len):
            return max_len - min(HEAD, head_max_len)

    CappedHead.head_max_len = HEAD - 1
    with pytest.raises(runner.RunnerError, match="question"):
        runner.plan_lengths(CappedHead(), ["w"])

    short = FakeEncoder()
    short.max_positions = 700
    with pytest.raises(runner.RunnerError, match="support"):
        runner.plan_lengths(short, ["w " * 650])


# --- identities ---------------------------------------------------------------------------


@pytest.mark.parametrize(
    "edit",
    [
        {"dataset_id": "other"},
        {"fold": 2},
        {"role": "valid"},
        {"state_sha256": "0" * 64},
        {"row_id": 99},  # duplicates the second row
        {"row_id": "100"},
    ],
)
def test_identity_mismatches_are_rejected(tmp_path, edit):
    write_role(tmp_path, 1, "fit", ["a", "b"], r0=edit)
    with pytest.raises(runner.RunnerError):
        runner.load_role(tmp_path, 1, "fit")


@pytest.mark.parametrize("change", ["missing_line", "extra_line", "question", "extra_key"])
def test_changed_jsonl_is_rejected_even_with_a_matching_file_hash(tmp_path, change):
    write_role(tmp_path, 1, "fit", ["a", "b"])
    jsonl = tmp_path / "fold_1_fit.jsonl"
    lines = jsonl.read_text().splitlines()
    if change == "missing_line":
        lines = lines[:1]
    elif change == "extra_line":
        lines.append(lines[0])
    else:
        case = json.loads(lines[0])
        case["questions" if change == "question" else "net_bnb"] = {}
        lines[0] = json.dumps(case)
    jsonl.write_text("".join(line + "\n" for line in lines))
    sidecar = jsonl.with_suffix(".sidecar.json")
    with pytest.raises(runner.RunnerError, match="jsonl_sha256"):
        runner.load_role(tmp_path, 1, "fit")
    data = json.loads(sidecar.read_text())
    data["jsonl_sha256"] = hashlib.sha256(jsonl.read_bytes()).hexdigest()
    sidecar.write_text(json.dumps(data))
    with pytest.raises(runner.RunnerError):
        runner.load_role(tmp_path, 1, "fit")


def test_corpus_needs_all_files_from_one_dataset(tmp_path):
    write_corpus(tmp_path)
    sidecar = tmp_path / "fold_3_valid.sidecar.json"
    data = json.loads(sidecar.read_text())
    data["dataset_id"] = "other"
    for row in data["rows"]:
        row["dataset_id"] = "other"
    sidecar.write_text(json.dumps(data))
    with pytest.raises(runner.RunnerError, match="different datasets"):
        runner.load_corpus(tmp_path)
    sidecar.unlink()
    with pytest.raises(OSError):
        runner.load_corpus(tmp_path)


# --- private checkpoint -------------------------------------------------------------------


def test_shared_or_linked_checkpoints_are_refused(tmp_path, monkeypatch):
    base = write_checkpoint(tmp_path / "private")
    assert runner.require_private_dir(base) == base.resolve()
    with pytest.raises(runner.RunnerError, match="shared cache"):
        runner.require_private_dir(write_checkpoint(tmp_path / "models--x" / "snapshots"))
    monkeypatch.setenv("HF_HOME", str(tmp_path))
    with pytest.raises(runner.RunnerError, match="shared cache"):
        runner.require_private_dir(base)
    monkeypatch.delenv("HF_HOME")
    (tmp_path / "link").symlink_to(base)
    with pytest.raises(runner.RunnerError):
        runner.require_private_dir(tmp_path / "link")
    (tmp_path / "blob").write_text("shared")
    (base / "tokenizer" / "tokenizer_config.json").symlink_to(tmp_path / "blob")
    with pytest.raises(runner.RunnerError, match="symlink"):
        runner.require_private_dir(base)
    (base / "tokenizer" / "tokenizer_config.json").unlink()
    (base / "tokenizer" / "tokenizer_config.json").hardlink_to(tmp_path / "blob")
    with pytest.raises(runner.RunnerError, match="shared with another"):
        runner.require_private_dir(base)


def hub_metadata(base: Path, commit: str) -> None:
    for name, sha in runner.checkpoint_hashes(base).items():
        data = (base / name).read_bytes()
        etag = sha if name == "model.safetensors" else None
        etag = etag or hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()
        meta = base / ".cache" / "huggingface" / "download" / f"{name}.metadata"
        meta.parent.mkdir(parents=True, exist_ok=True)
        meta.write_text(f"{commit}\n{etag}\n1.0\n")


def test_manifest_needs_pinned_provenance_before_touching_the_tokenizer(tmp_path, monkeypatch):
    fixed = []
    monkeypatch.setattr(runner, "_laya_fix_tokenizer", fixed.append)
    base = write_checkpoint(tmp_path / "base")
    out = tmp_path / "manifest.json"
    with pytest.raises(runner.RunnerError, match="provenance"):
        runner.write_manifest(base, out)
    hub_metadata(base, "0" * 40)
    with pytest.raises(runner.RunnerError, match="pinned"):
        runner.write_manifest(base, out)
    hub_metadata(base, runner.MODEL_REVISION)
    (base / "model.safetensors").write_text("tampered")
    with pytest.raises(runner.RunnerError, match="differs"):
        runner.write_manifest(base, out)
    assert not fixed and not out.exists()
    (base / "model.safetensors").write_text("weights")
    runner.write_manifest(base, out)
    assert fixed == [str(base.resolve())]
    runner.verify_manifest(base, out)
    (base / "tokenizer" / "tokenizer.json").write_text("{ }")
    with pytest.raises(runner.RunnerError, match="differ from the manifest"):
        runner.verify_manifest(base, out)


# --- scoring ------------------------------------------------------------------------------


def test_scores_follow_the_sidecar_schema_and_prompts_carry_no_labels(study):
    paths = score(study)
    assert [p.relative_to(study.scores).as_posix() for p in paths] == [
        "zero_shot/fold_1_calibration.scores.jsonl",
        "zero_shot/fold_1_valid.scores.jsonl",
    ]
    lines = [json.loads(line) for line in paths[1].read_text().splitlines()]
    sidecar = json.loads((study.jsonl / "fold_1_valid.sidecar.json").read_text())
    keys = ("dataset_id", "fold", "role", "row_id", "state_sha256")
    assert lines == [{**{k: row[k] for k in keys}, "p_win": 0.25} for row in sidecar["rows"]]
    assert [line["row_id"] for line in lines] == [100, 99]
    for states, questions, max_len in study.agent.calls:
        assert questions == {"outcome": runner.QUESTION} and max_len == 640
        assert "unsellable" not in states[0]
    meta = json.loads(paths[1].with_suffix(".meta.json").read_text())
    assert meta["checkpoint_sha256"] == runner.checkpoint_hashes(study.base)
    assert meta["scores_sha256"] == hashlib.sha256(paths[1].read_bytes()).hexdigest()
    assert (meta["max_len"], meta["raised_to_768"], meta["rows"]) == (640, False, 2)
    assert meta["encoded_max"] == HEAD + meta["longest_state_tokens"]
    assert 0 <= meta["latency_p50_ms"] <= meta["latency_p95_ms"]
    assert meta["model_revision"] == runner.MODEL_REVISION
    runtime = (meta["device"], meta["dtype"], meta["cpu_fallbacks"])
    assert runtime == ("cpu", "torch.float32", 0) and study.devices == ["cpu"]
    assert "fit_sha256" not in meta
    assert meta["numeric_report_sha256"] == runner.sha256_file(study.numeric)
    with pytest.raises(runner.RunnerError, match="written once"):
        score(study)


def test_floor_and_tuned_use_the_same_max_len_and_tuned_is_bound_to_its_fold(study):
    write_corpus(study.jsonl, words=620)
    score(study)
    floor = list(study.agent.calls)
    fit_sha = runner.load_role(study.jsonl, 1, "fit").jsonl_sha256
    tuned = write_checkpoint(study.tmp / "tuned", max_len=768)
    manifest = write_manifest(study.tmp / "tuned.json", tuned, fold=1, fit_sha256=fit_sha)
    study.agent.calls.clear()
    paths = score(study, "tuned", tuned, manifest)
    assert study.agent.calls == floor
    assert {call[2] for call in floor} == {768}
    for path in paths:
        assert json.loads(path.with_suffix(".meta.json").read_text())["fit_sha256"] == fit_sha
    with pytest.raises(runner.RunnerError, match="not trained on this fold"):
        score(study, "tuned", tuned, manifest, fold=2)
    with pytest.raises(runner.RunnerError, match="base checkpoint"):
        score(study, "zero_shot", tuned, manifest, fold=2)
    short = write_checkpoint(study.tmp / "short", max_len=640)
    manifest = write_manifest(study.tmp / "short.json", short, fold=2, fit_sha256="x")
    with pytest.raises(runner.RunnerError):
        score(study, "tuned", short, manifest, fold=2)


@pytest.mark.parametrize("p_win", [float("nan"), -0.1, 1.1, None, True])
def test_invalid_probabilities_write_nothing(study, p_win):
    study.agent.p_win = p_win
    with pytest.raises(runner.RunnerError, match="probability"):
        score(study)
    assert not study.scores.exists()


def test_a_failure_in_the_second_role_writes_neither(study, monkeypatch):
    real = runner.score_role

    def fail_on_valid(agent, data, plan):
        if data.role == "valid":
            raise runner.RunnerError("boom")
        return real(agent, data, plan)

    monkeypatch.setattr(runner, "score_role", fail_on_valid)
    with pytest.raises(runner.RunnerError, match="boom"):
        score(study)
    assert not study.scores.exists()


def test_a_truncated_forward_writes_nothing(study):
    study.agent.truncated = True
    with pytest.raises(runner.RunnerError, match="truncated"):
        score(study)
    assert not study.scores.exists()


# --- runtime ------------------------------------------------------------------------------


@pytest.mark.parametrize(
    ("requested", "actual", "ok"),
    [
        ("cpu", "cpu", True),
        ("cuda", "cuda", True),
        ("cuda", "cuda:0", True),
        ("cuda:1", "cuda:1", True),
        ("cuda", "cpu", False),
        ("cpu", "cuda", False),
        ("cuda", "cuda:1", False),
        ("cuda:1", "cuda:0", False),
        ("cuda:0", "cuda", False),
    ],
)
def test_scoring_needs_the_requested_device(study, requested, actual, ok):
    study.agent.device = actual
    if ok:
        paths = score(study, device=requested)
        assert json.loads(paths[0].with_suffix(".meta.json").read_text())["device"] == actual
        assert study.devices == [requested]
    else:
        with pytest.raises(runner.RunnerError, match="asked for device"):
            score(study, device=requested)
        assert not study.scores.exists() and not study.agent.calls


@pytest.mark.parametrize("call", [0, 1, 5])  # at load, on the longest forward, on the last row
def test_a_cpu_fallback_writes_nothing(study, call):
    if call:
        study.agent.after = {call: {"cpu_fallback_count": 1}}
    else:
        study.agent.cpu_fallback_count = 1
    with pytest.raises(runner.RunnerError, match="CPU fallbacks"):
        score(study)
    assert len(study.agent.calls) == call and not study.scores.exists()


@pytest.mark.parametrize("dtype", [None, ""])
def test_scoring_needs_a_reported_dtype(study, dtype):
    study.agent.dtype = dtype
    with pytest.raises(runner.RunnerError, match="dtype"):
        score(study)
    assert not study.scores.exists()


@pytest.mark.parametrize("call", [1, 3])
def test_a_precision_change_writes_nothing(study, call):
    study.agent.after = {call: {"dtype": "torch.float16"}}
    with pytest.raises(runner.RunnerError, match="changed device or dtype"):
        score(study)
    assert not study.scores.exists()


def test_a_longest_forward_of_another_length_writes_nothing(study):
    study.agent.extra_tokens = 1
    with pytest.raises(runner.RunnerError, match="planned length"):
        score(study)
    assert not study.scores.exists()


def test_a_scored_role_without_rows_writes_nothing(study):
    write_role(study.jsonl, 1, "valid", [])
    with pytest.raises(runner.RunnerError, match="no rows"):
        score(study)
    assert not study.scores.exists()


# --- numeric-first gate -------------------------------------------------------------------

NOT_PASSED = [
    {"protocol": "H4 v1"},
    {"dataset_id": "other"},
    {"decision": "insufficient data"},
    {"gate": {"decision": "insufficient data", "failures": []}},
    {"gate": {"decision": "ready for dry-run", "failures": ["fold 1: fit"]}},
    {"gate": None},
    {"fallback_trigger": "numeric_buy_pairs_lt_30"},
    {"drop": "fallback_trigger"},
    {"numeric_buy_pairs_lt_30": [2]},
    {"drop": "numeric_buy_pairs_lt_30"},
]


@pytest.mark.parametrize("edit", NOT_PASSED)
def test_numeric_report_must_show_a_pass_for_this_dataset(tmp_path, edit):
    path = write_numeric(tmp_path / "numeric.json")
    assert runner.load_numeric_report(path, DATASET_ID) == runner.sha256_file(path)
    with pytest.raises(runner.RunnerError, match="no numeric pass"):
        runner.load_numeric_report(write_numeric(path, **edit), DATASET_ID)


@pytest.mark.parametrize(
    ("command", "extra"),
    [
        ("plan-lengths", []),
        ("dry-run", ["--fold", "1"]),
        ("score", ["--fold", "1", "--model-tag", "zero_shot", "--scores-root", "unused"]),
    ],
)
def test_commands_refuse_without_a_numeric_pass(study, monkeypatch, capsys, command, extra):
    def never(*args, **kwargs):
        raise AssertionError("Laya must not be reached")

    for name in ("LayaEncoder", "load_agent", "laya_train"):
        monkeypatch.setattr(runner, name, never)
    write_numeric(study.numeric, dataset_id="other")
    assert cli(study, command, *extra) == 1
    assert "no numeric pass" in capsys.readouterr().err
    study.numeric.unlink()
    assert cli(study, command, *extra) == 1


def test_score_command_defaults_to_the_cpu(study):
    extra = ["--fold", "1", "--model-tag", "zero_shot", "--scores-root", str(study.scores)]
    assert cli(study, "score", *extra) == 0
    assert study.devices == ["cpu"]


# --- dry-run ------------------------------------------------------------------------------


@dataclass
class FakeTrainConfig:
    calib_frac: float
    seed: int
    epochs: int
    micro_batch: int
    grad_accum: int
    max_len: int
    eval_data: str | None = None


def test_dry_run_takes_only_the_fit_file_with_the_frozen_config(study, monkeypatch, capsys):
    calls = []

    def dry_run(data, model_dir, config):
        calls.append((data, config))
        return {
            "rows_read": 2,
            "train_items": 2,
            "calibration_items": 0,
            "effective_batch": 64,
            "optimizer_updates": 4,
            "max_len": config.max_len,
            "skipped": {},
        }

    monkeypatch.setattr(runner, "laya_train", lambda: (FakeTrainConfig, dry_run))
    assert cli(study, "dry-run", "--fold", "2") == 0
    assert calls == [(str(study.jsonl / "fold_2_fit.jsonl"), FakeTrainConfig(0, 0, 4, 4, 16, 640))]
    report = json.loads(capsys.readouterr().out)
    assert report == {
        "fold": 2,
        "rows_read": 2,
        "train_items": 2,
        "effective_batch": 64,
        "optimizer_updates": 4,
        "max_len": 640,
    }
    with pytest.raises(SystemExit):
        cli(study, "dry-run", "--fold", "2", "--eval", str(study.jsonl / "fold_2_valid.jsonl"))
    assert len(calls) == 1


def test_plan_lengths_command(study, capsys):
    assert cli(study, "plan-lengths") == 0
    report = json.loads(capsys.readouterr().out)
    assert report["max_len"] == 640 and len(report["rows"]) == 9


# --- Kaggle recipe ------------------------------------------------------------------------


def stage_args(tmp_path: Path) -> dict:
    base = write_base(tmp_path / "local-base")
    return {
        "jsonl_dir": write_corpus(tmp_path / "jsonl"),
        "out": tmp_path / "stage",
        "dataset_id": "owner/laya-h4-fit",
        "max_len": 640,
        "numeric_report": write_numeric(tmp_path / "numeric.json"),
        "base_manifest": write_manifest(tmp_path / "local-base.manifest.json", base),
    }


def staged(tmp_path: Path, **options) -> Path:
    args = {**stage_args(tmp_path), **options}
    recipe.stage(**args)
    return args["out"]


def edit_json(path: Path, drop: str = "", **edits) -> None:
    data = {**json.loads(path.read_text()), **edits}
    data.pop(drop, None)
    path.write_text(json.dumps(data))


def test_stage_uploads_only_fit_files_and_stays_private(tmp_path):
    out = staged(tmp_path)
    assert {p.name for p in (out / "dataset").iterdir()} == recipe.DATASET_FILES
    meta = json.loads((out / "kernel" / "kernel-metadata.json").read_text())
    assert meta["is_private"] is True and meta["dataset_sources"] == ["owner/laya-h4-fit"]
    inputs = json.loads((out / "dataset" / "inputs.json").read_text())
    assert inputs.keys() == recipe.INPUT_KEYS and inputs["oom_retry_used"] is False
    assert inputs["numeric_report_sha256"] == runner.sha256_file(tmp_path / "numeric.json")
    local = tmp_path / "local-base.manifest.json"
    assert inputs["base_manifest_sha256"] == runner.sha256_file(local)
    assert inputs["base_files"] == json.loads(local.read_text())["files"]


def test_stage_writes_harmless_placeholders_under_the_same_ids(tmp_path):
    out = staged(tmp_path)
    data, kernel = out / "privacy" / "dataset", out / "privacy" / "kernel"
    assert {p.name for p in data.iterdir()} == {"placeholder.txt", "dataset-metadata.json"}
    real = (out / "dataset" / "dataset-metadata.json").read_text()
    assert (data / "dataset-metadata.json").read_text() == real
    meta = json.loads((kernel / "kernel-metadata.json").read_text())
    real = json.loads((out / "kernel" / "kernel-metadata.json").read_text())
    assert meta["id"] == real["id"] and meta["is_private"] is True
    assert not (meta["enable_gpu"] or meta["enable_internet"] or "machine_shape" in meta)
    assert not any(value for key, value in meta.items() if key.endswith("_sources"))
    assert (kernel / meta["code_file"]).read_text() == recipe.PLACEHOLDER_SCRIPT


@pytest.mark.parametrize("edit", [{"dataset_id": "other"}, {"numeric_buy_pairs_lt_30": [1]}])
def test_stage_refuses_without_a_numeric_pass(tmp_path, edit):
    args = stage_args(tmp_path)
    write_numeric(args["numeric_report"], **edit)
    with pytest.raises(runner.RunnerError, match="no numeric pass"):
        recipe.stage(**args)
    assert not args["out"].exists()


@pytest.mark.parametrize(
    "edit",
    [
        {"revision": "0" * 40},
        {"files": {}},
        {"files": {"model.safetensors": "short"}},
        {"fold": 1},
        {"fit_sha256": "0" * 64},
    ],
)
def test_stage_refuses_another_base_manifest(tmp_path, edit):
    args = stage_args(tmp_path)
    edit_json(args["base_manifest"], **edit)
    with pytest.raises(recipe.RecipeError, match="base-manifest"):
        recipe.stage(**args)
    assert not args["out"].exists()


def test_stage_command_needs_both_proofs_and_carries_the_used_retry(tmp_path):
    args = stage_args(tmp_path)
    argv = ["stage", "--jsonl-dir", str(args["jsonl_dir"]), "--out", str(args["out"])]
    argv += ["--dataset-id", args["dataset_id"], "--max-len", "640"]
    proofs = ["--numeric-report", str(args["numeric_report"])]
    proofs += ["--base-manifest", str(args["base_manifest"])]
    for missing in (proofs[:2], proofs[2:]):
        with pytest.raises(SystemExit):
            recipe.main(argv + missing)
    assert recipe.main([*argv, *proofs, "--oom-retry-used"]) == 0
    assert json.loads((args["out"] / "dataset" / "inputs.json").read_text())["oom_retry_used"]


@pytest.mark.parametrize(
    "problem",
    [
        "extra_file",
        "secret",
        "public",
        "changed",
        "placeholder_script",
        "placeholder_data",
        "placeholder_gpu",
        "missing_placeholder",
    ],
)
def test_preflight_refuses(tmp_path, problem):
    out = staged(tmp_path)
    fit = out / "dataset" / "fold_1_fit.jsonl"
    privacy = out / "privacy"
    if problem == "extra_file":
        (out / "dataset" / "fold_1_valid.jsonl").write_text("{}\n")
    elif problem == "secret":
        fit.write_text(fit.read_text().replace("w w", "hf_" + "a" * 34, 1))
    elif problem == "changed":
        fit.write_text(fit.read_text().replace("w w", "w x", 1))
    elif problem == "public":
        edit_json(out / "kernel" / "kernel-metadata.json", is_private=False)
    elif problem == "placeholder_script":
        (privacy / "kernel" / "placeholder.py").write_text("import torch\n")
    elif problem == "placeholder_data":
        (privacy / "dataset" / "placeholder.txt").write_text(fit.read_text())
    elif problem == "placeholder_gpu":
        edit_json(privacy / "kernel" / "kernel-metadata.json", enable_gpu=True)
    else:
        (privacy / "dataset" / "placeholder.txt").unlink()
    with pytest.raises(recipe.RecipeError):
        recipe.preflight(out)


@pytest.mark.parametrize(
    "edit",
    [
        {"oom_retry_used": "no"},
        {"oom_retry_used": 0},
        {"max_len": 640.0},
        {"prior_gpu_seconds": -1},
        {"prior_gpu_seconds": "0"},
        {"base_files": {}},
        {"base_files": {"model.safetensors": "x"}},
        {"base_manifest_sha256": None},
        {"numeric_report_sha256": "x"},
        {"fit_sha256": {}},
        {"note": "extra"},
        {"drop": "numeric_report_sha256"},
    ],
)
def test_preflight_validates_inputs_types(tmp_path, edit):
    out = staged(tmp_path)
    edit_json(out / "dataset" / "inputs.json", **edit)
    with pytest.raises(recipe.RecipeError, match="inputs.json"):
        recipe.preflight(out)


def test_preflight_needs_kaggle_to_report_both_as_private(tmp_path, capsys):
    out = staged(tmp_path)
    remote = tmp_path / "remote.json"

    def check(flag, data):
        remote.write_text(json.dumps(data))
        recipe.preflight(out, **{flag: remote})

    info = {"datasetSlug": "laya-h4-fit", "ownerUser": "owner", "isPrivate": True}
    check("remote_dataset", {"info": info})
    check("remote_kernel", {"id": "owner/laya-h4-fit-train", "is_private": True})
    for data in (
        {},
        {"info": {**info, "datasetSlug": "another"}},
        {"info": {k: v for k, v in info.items() if k != "isPrivate"}},  # the CLI omits false
    ):
        with pytest.raises(recipe.RecipeError, match="private"):
            check("remote_dataset", data)
    for data in (
        {},
        {"id": "owner/laya-h4-fit-train", "is_private": False},
        {"id": "owner/another", "is_private": True},
    ):
        with pytest.raises(recipe.RecipeError, match="private"):
            check("remote_kernel", data)
    for flag in ("--remote-dataset", "--remote-kernel"):
        argv = ["preflight", "--stage", str(out), flag, str(tmp_path / "not-downloaded.json")]
        assert recipe.main(argv) == 1
    assert "preflight ok" not in capsys.readouterr().out


class Clock:
    now = 0.0

    def __call__(self):
        return self.now


def fake_training(clock, codes, seconds=3600):
    calls = []

    def train(fold, micro, accum, timeout):
        calls.append((fold, micro, accum, timeout))
        clock.now += seconds
        return codes.pop(0) if codes else 0

    return train, calls


def test_folds_run_in_order_and_one_oom_retries_at_2x32():
    clock, report, updates = Clock(), {}, []
    train, calls = fake_training(clock, [0, recipe.OOM_EXIT])

    def on_update():
        updates.append((len(report["attempts"]), report["oom_retry_used"], report["gpu_seconds"]))

    recipe.run_folds(train, report, on_update=on_update, clock=clock)
    assert [c[:3] for c in calls] == [(1, 4, 16), (2, 4, 16), (2, 2, 32), (3, 2, 32)]
    assert [c[3] for c in calls] == [9 * 3600 - 3600 * i for i in range(4)]
    assert report["gpu_seconds"] == 4 * 3600
    assert [a["outcome"] for a in report["attempts"]] == ["ok", "oom", "ok", "ok"]
    assert updates == [(1, False, 3600), (2, True, 7200), (3, True, 10800), (4, True, 14400)]


@pytest.mark.parametrize("codes", [[recipe.OOM_EXIT, recipe.OOM_EXIT], [1]])
def test_second_oom_or_any_error_stops(codes):
    clock, report, updates = Clock(), {}, []
    train, calls = fake_training(clock, list(codes))
    with pytest.raises(recipe.RecipeError, match="failed"):
        recipe.run_folds(train, report, on_update=lambda: updates.append(1), clock=clock)
    assert len(calls) == len(codes) == len(updates)
    assert report["gpu_seconds"] == 3600 * len(codes)


def test_a_used_oom_retry_starts_at_2x32_with_no_retry_left():
    clock, report = Clock(), {}
    train, calls = fake_training(clock, [])
    recipe.run_folds(train, report, oom_retry_used=True, clock=clock)
    assert [c[:3] for c in calls] == [(1, 2, 32), (2, 2, 32), (3, 2, 32)]
    train, calls = fake_training(clock, [recipe.OOM_EXIT])
    with pytest.raises(recipe.RecipeError, match="failed"):
        recipe.run_folds(train, report, oom_retry_used=True, clock=clock)
    assert len(calls) == 1 and report["oom_retry_used"] is True


def test_the_cap_counts_earlier_runs_and_timeouts():
    clock, report, updates = Clock(), {}, []
    train, calls = fake_training(clock, [])
    with pytest.raises(recipe.RecipeError, match="cap"):
        recipe.run_folds(train, report, prior_seconds=8 * 3600, clock=clock)
    assert len(calls) == 1 and calls[0][3] == 3600

    def timeout(*args):
        clock.now += 100
        raise subprocess.TimeoutExpired("train", args[-1])

    with pytest.raises(recipe.RecipeError, match="cap"):
        recipe.run_folds(timeout, report, on_update=lambda: updates.append(1), clock=clock)
    assert report["gpu_seconds"] == 100 and report["attempts"][0]["outcome"] == "cap"
    assert updates == [1]


def read_report(work: Path) -> dict:
    data = (work / "report.json").read_bytes()
    recorded = (work / "report.json.sha256").read_text()
    assert recorded == f"{hashlib.sha256(data).hexdigest()}  report.json\n"
    return json.loads(data)


def test_report_is_replaced_with_its_hash(tmp_path):
    for attempts in (0, 1):
        recipe.write_report(tmp_path, {"attempts": attempts})
        assert read_report(tmp_path) == {"attempts": attempts}
    assert sorted(p.name for p in tmp_path.iterdir()) == ["report.json", "report.json.sha256"]


@pytest.fixture
def kaggle(tmp_path, monkeypatch):
    """A fake Kaggle machine: nvidia-smi, pip, the Hub, Laya's tokenizer fix and the child."""
    machine = types.SimpleNamespace(
        work=tmp_path / "working",
        children=[],
        codes=[],
        seen=[],  # report.json as a killed child would leave it
        weights="weights",
    )
    machine.work.mkdir()

    def train_fold(base, fit, out_dir, max_len, micro, accum):
        machine.children.append((fit.name, max_len, micro, accum))
        machine.seen.append(read_report(machine.work))
        code = machine.codes.pop(0) if machine.codes else 0
        if code == 0:
            write_checkpoint(out_dir)
            (out_dir / "train_report.json").write_text("{}")
        return code

    def run(command, **kwargs):
        if command[0] == "nvidia-smi":
            return types.SimpleNamespace(stdout="Tesla T4\nTesla T4\n")
        if "pip" in command:
            assert command[-1] == "laya==0.6.0"
            return types.SimpleNamespace()
        assert kwargs["env"]["CUDA_VISIBLE_DEVICES"] == "0" and kwargs["timeout"] > 0
        return types.SimpleNamespace(returncode=recipe.main(command[2:]))

    def snapshot_download(repo, revision, local_dir, allow_patterns):
        assert (repo, revision) == (runner.MODEL_REPO, runner.MODEL_REVISION)
        write_checkpoint(local_dir)
        (local_dir / "model.safetensors").write_text(machine.weights)
        (local_dir / "tokenizer" / "tokenizer_config.json").write_text("as downloaded")

    def fix_tokenizer(path):
        Path(path, "tokenizer", "tokenizer_config.json").write_text("fixed")

    monkeypatch.setattr(recipe, "train_fold", train_fold)
    monkeypatch.setattr(recipe.subprocess, "run", run)
    hub = types.SimpleNamespace(snapshot_download=snapshot_download)
    monkeypatch.setitem(sys.modules, "huggingface_hub", hub)
    agent = types.SimpleNamespace(_fix_tokenizer_config=fix_tokenizer)
    monkeypatch.setitem(sys.modules, "laya", types.SimpleNamespace(agent=agent))
    monkeypatch.setitem(sys.modules, "laya.agent", agent)

    def go(**options):
        out = staged(tmp_path, **options)
        recipe.kaggle_run(out / "dataset", machine.work, tmp_path / "tmp")

    machine.run = go
    return machine


def test_kaggle_run_wires_the_child_and_its_manifests_load_in_the_runner(
    tmp_path, monkeypatch, kaggle
):
    kaggle.run()

    assert kaggle.children == [(f"fold_{f}_fit.jsonl", 640, 4, 16) for f in (1, 2, 3)]
    assert [len(r["attempts"]) for r in kaggle.seen] == [0, 1, 2]
    report = read_report(kaggle.work)
    assert report["status"] == "ok" and report["gpu_seconds"] > 0
    assert report["base_sha256"] == report["inputs"]["base_files"]
    assert report["oom_retry_used"] is False
    monkeypatch.setattr(runner, "_laya_fix_tokenizer", lambda path: None)
    manifest = runner.write_manifest(
        kaggle.work / "fold_2", tmp_path / "local.json", kaggle.work / "fold_2.manifest.json"
    )
    assert manifest["fold"] == 2
    assert manifest["fit_sha256"] == runner.load_role(tmp_path / "jsonl", 2, "fit").jsonl_sha256


def test_kaggle_run_refuses_another_base_before_training(kaggle):
    kaggle.weights = "other weights"
    with pytest.raises(recipe.RecipeError, match="differs from the local base"):
        kaggle.run()
    report = read_report(kaggle.work)
    assert not kaggle.children and report["status"] == "failed"
    assert report["gpu_seconds"] > 0 and report["oom_retry_used"] is False


def test_kaggle_report_keeps_the_used_retry_for_a_restage(kaggle):
    kaggle.codes = [recipe.OOM_EXIT, 1]
    with pytest.raises(recipe.RecipeError, match="exit code 1"):
        kaggle.run()
    assert kaggle.seen[1]["oom_retry_used"] is True  # on disk even if the retry is killed
    report = read_report(kaggle.work)
    assert [a["outcome"] for a in report["attempts"]] == ["oom", "failed"]
    assert report["oom_retry_used"] is True and report["status"] == "failed"


def test_kaggle_run_after_a_used_retry_has_none_left(kaggle):
    kaggle.codes = [recipe.OOM_EXIT]
    with pytest.raises(recipe.RecipeError, match="exit code 75"):
        kaggle.run(oom_retry_used=True)
    assert kaggle.children == [("fold_1_fit.jsonl", 640, 2, 32)]


# --- the training child -------------------------------------------------------------------


@pytest.fixture
def child(tmp_path, monkeypatch):
    """``train_fold`` over fake torch, Laya and transformers modules."""
    write_role(tmp_path, 1, "fit", ["w " * 10, "w " * 20])
    fake = types.SimpleNamespace(
        base=write_checkpoint(tmp_path / "base"),
        fit=tmp_path / "fold_1_fit.jsonl",
        out=tmp_path / "fold_1",
        summary={"train_items": 2, "calibration_items": 0, "eval_items": 0, "skipped": {}},
        oom=False,
        calls=[],
    )

    class OutOfMemory(RuntimeError):
        pass

    def finetune(fit, base, out, config, device):
        fake.calls.append((fit, config, device))
        (Path(out) / "checkpoint_latest").mkdir(parents=True)
        if fake.oom:
            raise OutOfMemory
        return fake.summary

    modules = {
        "torch": {"cuda": types.SimpleNamespace(OutOfMemoryError=OutOfMemory)},
        "transformers": {
            "AutoTokenizer": types.SimpleNamespace(
                from_pretrained=lambda path: types.SimpleNamespace(mask_token="[MASK]")
            )
        },
        "laya": {},
        "laya.agent": {
            "Agent": types.SimpleNamespace(_to_internal=lambda question: question),
            "_fix_tokenizer_config": lambda path: None,
        },
        "laya.common": {
            "encode_text": lambda tok, text, add_special_tokens: {"input_ids": text.split()},
            "serialize_state": lambda state: state,
            "state_room": lambda tok, question, max_len, head_max_len: max_len - HEAD,
        },
        "laya.train": {
            "TrainConfig": dict,
            "finetune": finetune,
            "read_jsonl": lambda path: [
                json.loads(line) for line in Path(path).read_text().splitlines()
            ],
        },
    }
    for name, members in modules.items():
        monkeypatch.setitem(sys.modules, name, types.SimpleNamespace(**members))
    fake.run = lambda max_len=640: recipe.train_fold(fake.base, fake.fit, fake.out, max_len, 4, 16)
    return fake


def test_train_fold_trains_on_the_fit_file_and_drops_the_duplicate_checkpoint(child):
    assert child.run() == 0
    config = {"calib_frac": 0, "seed": 0, "epochs": 4, "micro_batch": 4}
    config |= {"grad_accum": 16, "max_len": 640}
    assert child.calls == [(str(child.fit), config, "cuda")]
    assert child.out.is_dir() and not (child.out / "checkpoint_latest").exists()
    with pytest.raises(recipe.RecipeError, match="never resumed"):
        child.run()


def test_train_fold_refuses_truncation_before_finetuning(child):
    with pytest.raises(recipe.RecipeError, match="fold_1_fit.jsonl:2: would be truncated"):
        child.run(max_len=HEAD + 15)
    assert not child.calls and not child.out.exists()


def test_train_fold_reports_cuda_oom_with_its_own_exit_code(child):
    child.oom = True
    assert child.run() == recipe.OOM_EXIT == 75


@pytest.mark.parametrize(
    "edit",
    [{"train_items": 1}, {"calibration_items": 1}, {"eval_items": 1}, {"skipped": {"x": 1}}],
)
def test_train_fold_needs_exactly_the_fit_rows(child, edit):
    child.summary.update(edit)
    with pytest.raises(recipe.RecipeError, match="exactly the fit rows"):
        child.run()
