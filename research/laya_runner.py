"""Offline H4 v2 Laya runner: token-length plan, dry-run and raw p(win) scoring.

Standard library only; Laya 0.6.0 is imported lazily, so run it with the pinned Laya
environment's python (tests use fakes and need no Laya). It never downloads anything and
only loads a private checkpoint copy that has a verified manifest.

    python laya_runner.py manifest --model-dir D --out M.json [--expected fold_N.manifest.json]
    python laya_runner.py plan-lengths --jsonl-dir J --model-dir D --manifest M.json \\
        --numeric-report R.json
    python laya_runner.py dry-run --jsonl-dir J --model-dir D --manifest M.json \\
        --numeric-report R.json --fold N
    python laya_runner.py score --jsonl-dir J --model-dir D --manifest M.json \\
        --numeric-report R.json --fold N --model-tag zero_shot|tuned --scores-root S \\
        [--device cpu|cuda|cuda:0]

``manifest`` accepts either an ``hf download --revision <pin> --local-dir D`` copy (base) or a
copy that matches the manifest the Kaggle recipe saved (tuned). ``score`` writes
``S/<model_tag>/fold_N_{calibration,valid}.scores.jsonl`` plus ``.scores.meta.json``; each score
line is ``{"dataset_id", "fold", "role", "row_id", "state_sha256", "p_win"}`` in sidecar order.
Every command that reads the corpus first needs the ``laya_compare.py numeric`` report to pass.
Scoring stops before writing if Laya is not on the requested device or fell back to the CPU.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import sys
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path

LAYA_VERSION = "0.6.0"
MODEL_REPO = "convaiinnovations/laya"
MODEL_REVISION = "55cf4c4ebb4ebe31b2550e8bdf3bd21b99753851"
CHECKPOINT_PATTERNS = ("rl_agent_config.json", "model.safetensors", "tokenizer/*", "encoder/*")
MAX_LENS = (640, 768)
FOLDS = (1, 2, 3)
ROLES = ("fit", "calibration", "valid")
SCORED_ROLES = ("calibration", "valid")
MODEL_TAGS = ("zero_shot", "tuned")
TRAIN = {"calib_frac": 0, "seed": 0, "epochs": 4, "micro_batch": 4, "grad_accum": 16}
QUESTION_ID = "outcome"
PROTOCOL = "H4 v2"
NUMERIC_PASSED = "numeric passed, scores pending"
GATE_PASSED = "ready for dry-run"
# Copy of laya_dataset.QUESTION: the Laya environment has no pyarrow to import it from.
QUESTION = {
    "type": "choice",
    "instructions": "What happened after buying this new BSC token at its decision point?",
    "criteria": {
        "win": "the standard buy and exits closed with positive net BNB",
        "loss": "the standard buy and exits closed with zero or negative net BNB",
        "unsellable": "the position could not be sold within the horizon",
    },
}


class RunnerError(ValueError):
    """An H4 v2 invariant is broken; nothing may be scored."""


# --- private checkpoint -------------------------------------------------------------------


def require_private_dir(model_dir: Path) -> Path:
    """Laya rewrites tokenizer_config.json in place, so refuse anything that may be shared."""
    path = Path(model_dir)
    if path.is_symlink() or not path.is_dir():
        raise RunnerError(f"{path} is not a real directory")
    path = path.resolve()
    caches = [Path.home() / ".cache"]
    caches += [Path(os.environ[k]) for k in ("HF_HOME", "HF_HUB_CACHE") if os.environ.get(k)]
    if any(path.is_relative_to(c.resolve()) for c in caches) or any(
        part == "site-packages" or part.startswith("models--") for part in path.parts
    ):
        raise RunnerError(f"{path} is inside a shared cache; make a private copy")
    for root, dirs, files in os.walk(path):
        for name in dirs + files:
            info = os.lstat(os.path.join(root, name))
            if os.path.islink(os.path.join(root, name)):
                raise RunnerError(f"{path}: {name} is a symlink; make a private copy")
            if name in files and (info.st_nlink > 1 or info.st_uid != os.getuid()):
                raise RunnerError(f"{path}: {name} is shared with another path or user")
    return path


def sha256_file(path: Path) -> str:
    with open(path, "rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def checkpoint_hashes(model_dir: Path) -> dict[str, str]:
    path = require_private_dir(model_dir)
    files = sorted(f for p in CHECKPOINT_PATTERNS for f in path.glob(p) if f.is_file())
    hashes = {f.relative_to(path).as_posix(): sha256_file(f) for f in files}
    if not {"rl_agent_config.json", "model.safetensors"} <= hashes.keys() or not any(
        name.startswith("tokenizer/") for name in hashes
    ):
        raise RunnerError(f"{path} is not a Laya checkpoint (config, weights and tokenizer)")
    return hashes


def _verify_hub_file(model_dir: Path, name: str, sha256: str) -> None:
    """Check a file against the commit and etag ``hf download --local-dir`` recorded."""
    meta = model_dir / ".cache" / "huggingface" / "download" / f"{name}.metadata"
    if not meta.is_file():
        raise RunnerError(f"{name}: no download provenance; pass --expected or re-download")
    commit, etag = meta.read_text().split()[:2]
    if commit != MODEL_REVISION:
        raise RunnerError(f"{name}: downloaded at {commit}, not the pinned {MODEL_REVISION}")
    if len(etag) == 40:  # non-LFS files carry the git blob SHA-1
        data = (model_dir / name).read_bytes()
        actual = hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()
    else:
        actual = sha256
    if actual != etag:
        raise RunnerError(f"{name}: content differs from the pinned Hub file")


def _laya_fix_tokenizer(path: str) -> None:
    _require_laya()
    from laya.agent import _fix_tokenizer_config

    _fix_tokenizer_config(path)


def write_manifest(model_dir: Path, out: Path, expected: Path | None = None) -> dict:
    """Verify where the copy came from, normalise its tokenizer config once, record hashes."""
    model_dir = require_private_dir(model_dir)
    hashes = checkpoint_hashes(model_dir)
    extra = {}
    if expected is None:
        for name, digest in hashes.items():
            _verify_hub_file(model_dir, name, digest)
    else:
        source = json.loads(Path(expected).read_text())
        if source.get("revision") != MODEL_REVISION or source.get("files") != hashes:
            raise RunnerError(f"{model_dir} does not match {expected}")
        extra = {k: source[k] for k in ("fold", "fit_sha256", "max_len") if k in source}
    # Done here, not at load time, so later hash checks see the final bytes.
    _laya_fix_tokenizer(str(model_dir))
    manifest = {"revision": MODEL_REVISION, "files": checkpoint_hashes(model_dir), **extra}
    atomic_write(Path(out), json.dumps(manifest, indent=2, sort_keys=True) + "\n")
    return manifest


def verify_manifest(model_dir: Path, manifest_path: Path) -> dict:
    manifest = json.loads(Path(manifest_path).read_text())
    if manifest.get("revision") != MODEL_REVISION:
        raise RunnerError("manifest revision is not the pinned model revision")
    if manifest.get("files") != checkpoint_hashes(model_dir):
        raise RunnerError("checkpoint or tokenizer files differ from the manifest")
    return manifest


# --- corpus and identities ----------------------------------------------------------------


@dataclass(frozen=True)
class Item:
    row_id: int
    state: str
    state_sha256: str


@dataclass(frozen=True)
class RoleData:
    dataset_id: str
    fold: int
    role: str
    items: tuple[Item, ...]
    jsonl: Path
    jsonl_sha256: str
    sidecar_sha256: str


def load_role(jsonl_dir: Path, fold: int, role: str) -> RoleData:
    """One fold/role in sidecar order. Only identities and states leave the files."""
    jsonl = Path(jsonl_dir) / f"fold_{fold}_{role}.jsonl"
    where = jsonl.name
    sidecar_bytes = jsonl.with_suffix(".sidecar.json").read_bytes()
    sidecar = json.loads(sidecar_bytes)
    dataset_id, rows = sidecar.get("dataset_id"), sidecar.get("rows")
    if not isinstance(dataset_id, str) or not dataset_id or not isinstance(rows, list):
        raise RunnerError(f"{where}: sidecar needs dataset_id and rows")
    identity = (dataset_id, fold, role)
    data = jsonl.read_bytes()
    digest = hashlib.sha256(data).hexdigest()
    if (sidecar.get("fold"), sidecar.get("role")) != (fold, role) or sidecar.get(
        "jsonl_sha256"
    ) != digest:
        raise RunnerError(f"{where}: sidecar fold, role or jsonl_sha256 does not match")
    # split on "\n" only: states may hold other Unicode line separators
    lines = data.decode("utf-8").split("\n")
    if lines and not lines[-1]:
        lines.pop()
    if len(lines) != len(rows):
        raise RunnerError(f"{where}: {len(lines)} cases but {len(rows)} sidecar rows")
    items, seen = [], set()
    for number, (line, row) in enumerate(zip(lines, rows, strict=True), 1):
        row_id = row.get("row_id")
        if (row.get("dataset_id"), row.get("fold"), row.get("role")) != identity:
            raise RunnerError(f"{where}:{number}: identity differs from the sidecar header")
        if type(row_id) is not int or row_id < 0 or row_id in seen:
            raise RunnerError(f"{where}:{number}: invalid or duplicate row_id")
        seen.add(row_id)
        case = json.loads(line)
        state = case.get("state")
        if not case.keys() <= {"state", "questions", "expected"} or not isinstance(state, str):
            raise RunnerError(f"{where}:{number}: not a laya-train case")
        if case.get("questions") != {QUESTION_ID: QUESTION}:
            raise RunnerError(f"{where}:{number}: question differs from the frozen QUESTION")
        sha = hashlib.sha256(state.encode("utf-8")).hexdigest()
        if row.get("state_sha256") != sha:
            raise RunnerError(f"{where}:{number}: state_sha256 does not match")
        items.append(Item(row_id, state, sha))
    return RoleData(
        dataset_id,
        fold,
        role,
        tuple(items),
        jsonl,
        digest,
        hashlib.sha256(sidecar_bytes).hexdigest(),
    )


def load_corpus(jsonl_dir: Path) -> dict[tuple[int, str], RoleData]:
    """All nine fold/role files, because max_len is one value for the whole study."""
    corpus = {(f, r): load_role(jsonl_dir, f, r) for f in FOLDS for r in ROLES}
    if len({d.dataset_id for d in corpus.values()}) != 1:
        raise RunnerError("files come from different datasets")
    return corpus


# --- numeric-first gate -------------------------------------------------------------------


def load_numeric_report(path: Path, dataset_id: str) -> str:
    """sha256 of a ``laya_compare.py numeric`` report that lets Laya run on ``dataset_id``."""
    data = Path(path).read_bytes()
    report = json.loads(data)
    if not isinstance(report, dict):
        raise RunnerError(f"{path}: not a numeric report")
    gate = report.get("gate")
    checks = {
        "protocol": report.get("protocol") == PROTOCOL,
        "dataset_id": report.get("dataset_id") == dataset_id,
        "decision": report.get("decision") == NUMERIC_PASSED,
        "gate": isinstance(gate, dict)
        and gate.get("decision") == GATE_PASSED
        and gate.get("failures") == [],
        "fallback_trigger": "fallback_trigger" in report and report["fallback_trigger"] is None,
        "numeric_buy_pairs_lt_30": report.get("numeric_buy_pairs_lt_30") == [],
    }
    wrong = [name for name, ok in checks.items() if not ok]
    if wrong:
        raise RunnerError(
            f"{path}: no numeric pass for dataset {dataset_id} (wrong: {', '.join(wrong)})"
        )
    return hashlib.sha256(data).hexdigest()


# --- Laya adapters ------------------------------------------------------------------------


def _require_laya() -> None:
    import laya

    if laya.__version__ != LAYA_VERSION:
        raise RunnerError(f"needs laya {LAYA_VERSION}, found {laya.__version__}")


class LayaEncoder:
    """Real encoded lengths, computed the way ``Agent.predict_batch`` encodes a row."""

    def __init__(self, model_dir: Path):
        _require_laya()
        from laya.agent import Agent
        from transformers import AutoTokenizer

        config = json.loads((model_dir / "rl_agent_config.json").read_text(encoding="utf-8-sig"))
        encoder = json.loads((model_dir / "encoder" / "config.json").read_text())
        self.head_max_len = config.get("head_max_len", 192)
        self.max_positions = encoder["max_position_embeddings"]
        self.tok = AutoTokenizer.from_pretrained(model_dir / "tokenizer")
        self.question = Agent._to_internal(QUESTION)

    def room(self, max_len: int, head_max_len: int) -> int:
        from laya.common import state_room

        return state_room(self.tok, self.question, max_len, head_max_len)

    def count(self, state: str) -> int:
        from laya.common import encode_text, serialize_state

        text = serialize_state(state).replace(self.tok.mask_token, " ")
        return len(encode_text(self.tok, text, add_special_tokens=False)["input_ids"])


def load_agent(model_dir: Path, device: str):
    _require_laya()
    from laya.agent import Agent

    return Agent(str(model_dir), device=device)


def laya_train():
    """``(TrainConfig, dry_run)`` from the installed Laya."""
    _require_laya()
    from laya.train import TrainConfig, dry_run

    return TrainConfig, dry_run


# --- lengths, dry-run, scoring ------------------------------------------------------------


@dataclass(frozen=True)
class LengthPlan:
    max_len: int
    longest_state_tokens: int
    longest_sequence: int
    states: int
    longest_state: str


def plan_lengths(encoder, states) -> LengthPlan:
    """640 for every row, or 768 if any state overflows; anything longer stops the study."""
    unique = list(dict.fromkeys(states))
    if not unique:
        raise RunnerError("no states to measure")
    tokens, longest = max(((encoder.count(s), s) for s in unique), key=lambda c: c[0])
    for max_len in MAX_LENS:
        room = encoder.room(max_len, encoder.head_max_len)
        if room != encoder.room(max_len, 10**6):
            raise RunnerError("head_max_len truncates the question")
        if tokens <= room:
            if max_len > encoder.max_positions:
                raise RunnerError(f"the encoder does not support max_len={max_len}")
            return LengthPlan(max_len, tokens, max_len - room + tokens, len(unique), longest)
    raise RunnerError(f"a state has {tokens} tokens and does not fit in max_len={MAX_LENS[-1]}")


def _runtime(agent, requested: str) -> tuple[str, str]:
    """Actual ``(device, dtype)``. Laya falls back to the CPU on its own, so never assume."""
    device = str(getattr(agent, "device", ""))
    kind, _, index = requested.partition(":")
    actual_kind, _, actual_index = device.partition(":")
    if actual_kind != kind or actual_index not in ({index} if index else {"", "0"}):
        raise RunnerError(f"asked for device {requested}, Laya is on {device or 'unknown'}")
    dtype = getattr(agent, "dtype", None)
    if dtype is None or not str(dtype):
        raise RunnerError("Laya does not report its dtype")
    fallbacks = getattr(agent, "cpu_fallback_count", None)
    if fallbacks != 0:
        raise RunnerError(f"Laya reports {fallbacks} CPU fallbacks; nothing is kept")
    return device, str(dtype)


def _predict(agent, state: str, max_len: int) -> tuple[dict, float]:
    start = time.perf_counter()
    result = agent.predict_batch([state], {QUESTION_ID: QUESTION}, max_len=max_len)[0]
    elapsed = time.perf_counter() - start
    usage = result["usage"]
    if usage["truncated"] or usage["state_tokens_dropped"]:
        raise RunnerError("Laya truncated a state; nothing from this role is kept")
    return result, elapsed


def score_role(agent, data: RoleData, plan: LengthPlan) -> tuple[list[dict], list[float]]:
    """Score lines in sidecar order and seconds per row, one row per forward."""
    records, seconds = [], []
    for item in data.items:
        result, elapsed = _predict(agent, item.state, plan.max_len)
        p_win = result["answers"][QUESTION_ID]["probabilities"]["win"]
        if type(p_win) not in (int, float) or not math.isfinite(p_win) or not 0 <= p_win <= 1:
            raise RunnerError(f"row {item.row_id}: invalid probability {p_win!r}")
        seconds.append(elapsed)
        records.append(
            {
                "dataset_id": data.dataset_id,
                "fold": data.fold,
                "role": data.role,
                "row_id": item.row_id,
                "state_sha256": item.state_sha256,
                "p_win": float(p_win),
            }
        )
    return records, seconds


def atomic_write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=path.parent, prefix=f".{path.name}.")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as stream:
            stream.write(text)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(tmp, path)
    except BaseException:
        os.unlink(tmp)
        raise


def _percentile_ms(seconds: list[float], q: float) -> float:
    return 1000 * sorted(seconds)[math.ceil(q * len(seconds)) - 1]


def score_fold(
    jsonl_dir: Path,
    model_dir: Path,
    manifest_path: Path,
    fold: int,
    model_tag: str,
    scores_root: Path,
    numeric_report: Path,
    device: str = "cpu",
) -> list[Path]:
    """Score calibration and valid of one fold. Zero-shot and tuned share every step."""
    if model_tag not in MODEL_TAGS:
        raise RunnerError(f"model_tag must be one of {MODEL_TAGS}")
    outputs = {
        role: Path(scores_root) / model_tag / f"fold_{fold}_{role}.scores.jsonl"
        for role in SCORED_ROLES
    }
    for path in outputs.values():
        if path.exists():
            raise RunnerError(f"{path} already exists; scores are written once")
    model_dir = require_private_dir(model_dir)
    manifest = verify_manifest(model_dir, manifest_path)
    corpus = load_corpus(jsonl_dir)
    numeric_sha256 = load_numeric_report(numeric_report, corpus[fold, "fit"].dataset_id)
    plan = plan_lengths(LayaEncoder(model_dir), (i.state for d in corpus.values() for i in d.items))
    config = json.loads((model_dir / "rl_agent_config.json").read_text(encoding="utf-8-sig"))
    if model_tag == "tuned":
        # A checkpoint of another fold was trained on rows this fold validates on.
        if (manifest.get("fold"), manifest.get("fit_sha256")) != (
            fold,
            corpus[fold, "fit"].jsonl_sha256,
        ):
            raise RunnerError("checkpoint was not trained on this fold's fit file")
        if config.get("max_len") != plan.max_len:
            raise RunnerError(f"checkpoint max_len differs from the planned {plan.max_len}")
    elif "fold" in manifest:
        raise RunnerError("zero_shot needs the base checkpoint, not a fine-tuned one")
    agent = load_agent(model_dir, device)
    runtime = _runtime(agent, device)
    longest, _ = _predict(agent, plan.longest_state, plan.max_len)
    if _runtime(agent, device) != runtime:
        raise RunnerError("Laya changed device or dtype on the longest forward")
    if longest["usage"]["input_tokens"] != plan.longest_sequence:
        raise RunnerError("the longest forward does not match the planned length")
    if not all(corpus[fold, role].items for role in outputs):
        raise RunnerError(f"fold {fold} has a scored role with no rows")
    # Score both roles before writing either, so a failed run leaves nothing to clean up.
    scored = {role: score_role(agent, corpus[fold, role], plan) for role in outputs}
    if _runtime(agent, device) != runtime:
        raise RunnerError("Laya changed device or dtype while scoring")
    for role, path in outputs.items():
        data = corpus[fold, role]
        records, seconds = scored[role]
        text = "".join(json.dumps(r) + "\n" for r in records)
        atomic_write(path, text)
        meta = {
            "model_tag": model_tag,
            "laya_version": LAYA_VERSION,
            "model_repo": MODEL_REPO,
            "model_revision": MODEL_REVISION,
            "checkpoint_sha256": manifest["files"],
            "checkpoint_temperature": config.get("temperature"),
            "checkpoint_temperature_by_options": config.get("temperature_by_options"),
            "dataset_id": data.dataset_id,
            "fold": fold,
            "role": role,
            "rows": len(records),
            "jsonl_sha256": data.jsonl_sha256,
            "sidecar_sha256": data.sidecar_sha256,
            "max_len": plan.max_len,
            "encoded_max": plan.longest_sequence,
            "longest_state_tokens": plan.longest_state_tokens,
            "raised_to_768": plan.max_len == 768,
            "elapsed_s": sum(seconds),
            "latency_p50_ms": _percentile_ms(seconds, 0.50),
            "latency_p95_ms": _percentile_ms(seconds, 0.95),
            "device": runtime[0],
            "dtype": runtime[1],
            "cpu_fallbacks": 0,  # _runtime refuses anything else
            "numeric_report_sha256": numeric_sha256,
            "scores_path": str(path.resolve()),
            "scores_sha256": hashlib.sha256(text.encode("utf-8")).hexdigest(),
        }
        if model_tag == "tuned":
            meta["fit_sha256"] = manifest["fit_sha256"]  # equals the fit file, checked above
        atomic_write(
            path.with_suffix(".meta.json"), json.dumps(meta, indent=2, sort_keys=True) + "\n"
        )
    return list(outputs.values())


def dry_run_fold(jsonl_dir: Path, model_dir: Path, fold: int, max_len: int) -> dict:
    """``laya.train.dry_run`` on the fit file only: item counts and planned updates."""
    data = load_role(jsonl_dir, fold, "fit")
    train_config, dry_run = laya_train()
    summary = dry_run(str(data.jsonl), str(model_dir), train_config(**TRAIN, max_len=max_len))
    n = len(data.items)
    if (summary["rows_read"], summary["train_items"], summary["max_len"]) != (n, n, max_len) or (
        summary["calibration_items"] or summary["skipped"]
    ):
        raise RunnerError(f"dry-run did not take every fit row: {summary}")
    keys = ("rows_read", "train_items", "effective_batch", "optimizer_updates", "max_len")
    return {"fold": fold, **{k: summary[k] for k in keys}}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0], allow_abbrev=False)
    sub = parser.add_subparsers(dest="command", required=True)
    commands = {
        name: sub.add_parser(name, allow_abbrev=False)
        for name in ("manifest", "plan-lengths", "dry-run", "score")
    }
    for name, command in commands.items():
        command.add_argument("--model-dir", type=Path, required=True)
        if name != "manifest":
            command.add_argument("--jsonl-dir", type=Path, required=True)
            command.add_argument("--manifest", type=Path, required=True)
            command.add_argument("--numeric-report", type=Path, required=True)
    commands["manifest"].add_argument("--out", type=Path, required=True)
    commands["manifest"].add_argument("--expected", type=Path)
    for name in ("dry-run", "score"):
        commands[name].add_argument("--fold", type=int, choices=FOLDS, required=True)
    commands["score"].add_argument("--model-tag", choices=MODEL_TAGS, required=True)
    commands["score"].add_argument("--scores-root", type=Path, required=True)
    commands["score"].add_argument("--device", default="cpu")
    args = parser.parse_args(argv)
    # Set before transformers or huggingface_hub are imported: nothing is ever fetched.
    os.environ["HF_HUB_OFFLINE"] = os.environ["TRANSFORMERS_OFFLINE"] = "1"
    try:
        if args.command == "manifest":
            report = write_manifest(args.model_dir, args.out, args.expected)
        elif args.command == "score":
            paths = score_fold(
                args.jsonl_dir,
                args.model_dir,
                args.manifest,
                args.fold,
                args.model_tag,
                args.scores_root,
                args.numeric_report,
                args.device,
            )
            report = {"scores": [str(p) for p in paths]}
        else:
            model_dir = require_private_dir(args.model_dir)
            verify_manifest(model_dir, args.manifest)
            corpus = load_corpus(args.jsonl_dir)
            load_numeric_report(args.numeric_report, corpus[1, "fit"].dataset_id)
            plan = plan_lengths(
                LayaEncoder(model_dir), (i.state for d in corpus.values() for i in d.items)
            )
            if args.command == "dry-run":
                report = dry_run_fold(args.jsonl_dir, model_dir, args.fold, plan.max_len)
            else:
                report = {
                    "max_len": plan.max_len,
                    "raised_to_768": plan.max_len == 768,
                    "longest_state_tokens": plan.longest_state_tokens,
                    "longest_sequence": plan.longest_sequence,
                    "distinct_states": plan.states,
                    "rows": {f"{f}_{r}": len(d.items) for (f, r), d in corpus.items()},
                }
    except (RunnerError, OSError, json.JSONDecodeError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
