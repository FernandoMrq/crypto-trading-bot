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

    def __init__(self, p_win=0.25, truncated=False):
        self.p_win, self.truncated, self.calls = p_win, truncated, []

    def predict_batch(self, states, questions, max_len):
        self.calls.append((states, questions, max_len))
        tokens = len(states[0].split())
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


@pytest.fixture
def study(tmp_path, monkeypatch):
    jsonl = write_corpus(tmp_path / "jsonl")
    base = write_checkpoint(tmp_path / "base")
    agent = FakeAgent()
    monkeypatch.setattr(runner, "LayaEncoder", FakeEncoder)
    monkeypatch.setattr(runner, "load_agent", lambda model_dir, device: agent)
    return types.SimpleNamespace(
        jsonl=jsonl,
        base=base,
        manifest=write_manifest(tmp_path / "base.manifest.json", base),
        scores=tmp_path / "scores",
        agent=agent,
        tmp=tmp_path,
    )


def score(study, tag="zero_shot", model=None, manifest=None, fold=1):
    return runner.score_fold(
        study.jsonl,
        model or study.base,
        manifest or study.manifest,
        fold,
        tag,
        study.scores,
    )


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
    score(study, "tuned", tuned, manifest)
    assert study.agent.calls == floor
    assert {call[2] for call in floor} == {768}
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
    args = ["dry-run", "--jsonl-dir", str(study.jsonl), "--model-dir", str(study.base)]
    args += ["--manifest", str(study.manifest), "--fold", "2"]
    assert runner.main(args) == 0
    assert calls == [
        (str(study.jsonl / "fold_2_fit.jsonl"), FakeTrainConfig(0, 0, 4, 4, 16, 640))
    ]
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
        runner.main([*args, "--eval", str(study.jsonl / "fold_2_valid.jsonl")])
    assert len(calls) == 1


def test_plan_lengths_command(study, capsys):
    args = ["plan-lengths", "--jsonl-dir", str(study.jsonl), "--model-dir", str(study.base)]
    assert runner.main([*args, "--manifest", str(study.manifest)]) == 0
    report = json.loads(capsys.readouterr().out)
    assert report["max_len"] == 640 and len(report["rows"]) == 9


# --- Kaggle recipe ------------------------------------------------------------------------


def staged(tmp_path: Path) -> Path:
    out = tmp_path / "stage"
    recipe.stage(write_corpus(tmp_path / "jsonl"), out, "owner/laya-h4-fit", 640)
    return out


def test_stage_uploads_only_fit_files_and_stays_private(tmp_path):
    out = staged(tmp_path)
    assert {p.name for p in (out / "dataset").iterdir()} == recipe.DATASET_FILES
    meta = json.loads((out / "kernel" / "kernel-metadata.json").read_text())
    assert meta["is_private"] is True and meta["dataset_sources"] == ["owner/laya-h4-fit"]
    remote = tmp_path / "remote.json"
    remote.write_text(json.dumps({"info": {"isPrivate": True}}))
    recipe.preflight(out, remote_dataset=remote)
    remote.write_text(json.dumps({"info": {}}))  # the CLI omits false fields
    with pytest.raises(recipe.RecipeError, match="private"):
        recipe.preflight(out, remote_dataset=remote)
    with pytest.raises(recipe.RecipeError, match="private"):
        recipe.preflight(out, remote_kernel=remote)


@pytest.mark.parametrize("problem", ["extra_file", "secret", "public", "changed"])
def test_preflight_refuses(tmp_path, problem):
    out = staged(tmp_path)
    fit = out / "dataset" / "fold_1_fit.jsonl"
    if problem == "extra_file":
        (out / "dataset" / "fold_1_valid.jsonl").write_text("{}\n")
    elif problem == "secret":
        fit.write_text(fit.read_text().replace("w w", "hf_" + "a" * 34, 1))
    elif problem == "changed":
        fit.write_text(fit.read_text().replace("w w", "w x", 1))
    else:
        path = out / "kernel" / "kernel-metadata.json"
        path.write_text(path.read_text().replace('"is_private": true', '"is_private": false'))
    with pytest.raises(recipe.RecipeError):
        recipe.preflight(out)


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
    clock, report = Clock(), {}
    train, calls = fake_training(clock, [0, recipe.OOM_EXIT])
    recipe.run_folds(train, report, clock=clock)
    assert [c[:3] for c in calls] == [(1, 4, 16), (2, 4, 16), (2, 2, 32), (3, 2, 32)]
    assert [c[3] for c in calls] == [9 * 3600 - 3600 * i for i in range(4)]
    assert report["gpu_seconds"] == 4 * 3600
    assert [a["outcome"] for a in report["attempts"]] == ["ok", "oom", "ok", "ok"]


@pytest.mark.parametrize("codes", [[recipe.OOM_EXIT, recipe.OOM_EXIT], [1]])
def test_second_oom_or_any_error_stops(codes):
    clock, report = Clock(), {}
    train, calls = fake_training(clock, list(codes))
    with pytest.raises(recipe.RecipeError, match="failed"):
        recipe.run_folds(train, report, clock=clock)
    assert len(calls) == len(codes) and report["gpu_seconds"] == 3600 * len(codes)


def test_the_cap_counts_earlier_runs_and_timeouts():
    clock, report = Clock(), {}
    train, calls = fake_training(clock, [])
    with pytest.raises(recipe.RecipeError, match="cap"):
        recipe.run_folds(train, report, prior_seconds=8 * 3600, clock=clock)
    assert len(calls) == 1 and calls[0][3] == 3600

    def timeout(*args):
        clock.now += 100
        raise subprocess.TimeoutExpired("train", args[-1])

    with pytest.raises(recipe.RecipeError, match="cap"):
        recipe.run_folds(timeout, report, clock=clock)
    assert report["gpu_seconds"] == 100 and report["attempts"][0]["outcome"] == "cap"


def test_kaggle_run_wires_the_child_and_its_manifests_load_in_the_runner(
    tmp_path, monkeypatch
):
    out = staged(tmp_path)
    work, children = tmp_path / "working", []
    work.mkdir()

    def train_fold(base, fit, out_dir, max_len, micro, accum):
        children.append((fit.name, max_len, micro, accum))
        write_checkpoint(out_dir)
        (out_dir / "train_report.json").write_text("{}")
        return 0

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

    monkeypatch.setattr(recipe, "train_fold", train_fold)
    monkeypatch.setattr(recipe.subprocess, "run", run)
    hub = types.SimpleNamespace(snapshot_download=snapshot_download)
    monkeypatch.setitem(sys.modules, "huggingface_hub", hub)
    recipe.kaggle_run(out / "dataset", work, tmp_path / "tmp")

    assert children == [(f"fold_{f}_fit.jsonl", 640, 4, 16) for f in (1, 2, 3)]
    report = json.loads((work / "report.json").read_text())
    assert report["status"] == "ok" and report["gpu_seconds"] > 0
    assert (work / "report.json.sha256").read_text().startswith(
        hashlib.sha256((work / "report.json").read_bytes()).hexdigest()
    )
    monkeypatch.setattr(runner, "_laya_fix_tokenizer", lambda path: None)
    manifest = runner.write_manifest(
        work / "fold_2", tmp_path / "local.json", work / "fold_2.manifest.json"
    )
    assert manifest["fold"] == 2
    assert manifest["fit_sha256"] == runner.load_role(tmp_path / "jsonl", 2, "fit").jsonl_sha256
