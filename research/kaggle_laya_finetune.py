"""Private Kaggle recipe for the H4 v2 Laya fine-tune (see .docs/research/laya-kaggle-recipe.md).

This one file is the Kaggle script kernel and the local packer/checker. It never calls the
Kaggle CLI: uploading stays a manual step taken after ``preflight``.

    uv run python kaggle_laya_finetune.py stage --jsonl-dir J --dataset-id owner/slug \\
        --max-len 640 --numeric-report R.json --base-manifest base.manifest.json --out DIR \\
        [--prior-gpu-seconds S] [--oom-retry-used]
    uv run python kaggle_laya_finetune.py preflight --stage DIR \\
        [--remote-dataset F] [--remote-kernel F]

With no arguments it runs on Kaggle: folds 1, 2, 3, each from the fresh pinned base.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

LAYA_VERSION = "0.6.0"
MODEL_REPO = "convaiinnovations/laya"
MODEL_REVISION = "55cf4c4ebb4ebe31b2550e8bdf3bd21b99753851"
CHECKPOINT_PATTERNS = ("rl_agent_config.json", "model.safetensors", "tokenizer/*", "encoder/*")
MAX_LENS = (640, 768)
FOLDS = (1, 2, 3)
TRAIN = {"calib_frac": 0, "seed": 0, "epochs": 4}
BATCHES = ((4, 16), (2, 32))  # (micro_batch, grad_accum): the plan, then the one OOM retry
CAP_SECONDS = 9 * 3600
OOM_EXIT = 75
FIT_FILES = tuple(f"fold_{fold}_fit.jsonl" for fold in FOLDS)
DATASET_FILES = {*FIT_FILES, "inputs.json", "dataset-metadata.json"}
INPUT_KEYS = {
    "dataset",
    "study_dataset_id",
    "max_len",
    "prior_gpu_seconds",
    "oom_retry_used",
    "fit_sha256",
    "base_files",
    "base_manifest_sha256",
    "numeric_report_sha256",
}
DATASET_ID_PATTERN = r"[a-z0-9-]+/[a-z0-9-]{6,40}"
SCRIPT = "kaggle_laya_finetune.py"
# What goes up first, to read Kaggle's privacy flags before any study data or GPU run does.
PLACEHOLDER_FILE = "placeholder.txt"
PLACEHOLDER = "privacy placeholder: no study data\n"
PLACEHOLDER_SCRIPT_FILE = "placeholder.py"
PLACEHOLDER_SCRIPT = 'print("privacy placeholder: nothing runs here")\n'
SECRET_PATTERNS = {
    "private key block": r"-----BEGIN [A-Z ]*PRIVATE KEY-----",
    "64-hex key": r"(?<![0-9a-fA-F])(?:0x)?[0-9a-fA-F]{64}(?![0-9a-fA-F])",
    "Hugging Face token": r"\bhf_[A-Za-z0-9]{30,}",
    "Kaggle token": r"\bKGAT_[0-9a-f]{20,}",
    "Google API key": r"\bAIza[0-9A-Za-z_-]{35}",
    "API secret key": r"\bsk-[A-Za-z0-9_-]{20,}",
}


class RecipeError(RuntimeError):
    """A frozen constraint is not met; stop."""


def sha256_file(path: Path) -> str:
    with open(path, "rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def checkpoint_hashes(model_dir: Path) -> dict[str, str]:
    files = sorted(f for p in CHECKPOINT_PATTERNS for f in model_dir.glob(p) if f.is_file())
    return {f.relative_to(model_dir).as_posix(): sha256_file(f) for f in files}


def _read_json(path: Path) -> dict:
    return json.loads(Path(path).read_text(encoding="utf-8"))


def _write_json(path: Path, data: dict) -> None:
    Path(path).write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")


# --- before upload (local) ----------------------------------------------------------------


def check_secrets(path: Path) -> None:
    text = path.read_text(encoding="utf-8")
    for name, pattern in SECRET_PATTERNS.items():
        match = re.search(pattern, text)
        if match:  # never echo the match itself
            line = text.count("\n", 0, match.start()) + 1
            raise RecipeError(f"{path.name}:{line} looks like a {name}; not uploading")


def check_fit_file(path: Path) -> None:
    for number, line in enumerate(path.read_text(encoding="utf-8").split("\n"), 1):
        if line and json.loads(line).keys() != {"state", "questions", "expected"}:
            raise RecipeError(f"{path.name}:{number}: only state/questions/expected may go up")
    check_secrets(path)


def _is_sha256(value) -> bool:
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None


def _is_hashes(value) -> bool:
    return isinstance(value, dict) and bool(value) and all(map(_is_sha256, value.values()))


def check_inputs(inputs: dict) -> None:
    """``inputs.json`` holds file hashes, so its fields are pinned instead of secret-scanned."""
    if not isinstance(inputs, dict) or inputs.keys() != INPUT_KEYS:
        raise RecipeError(f"inputs.json must hold exactly {sorted(INPUT_KEYS)}")
    prior = inputs["prior_gpu_seconds"]
    valid = {
        "dataset": isinstance(inputs["dataset"], str)
        and re.fullmatch(DATASET_ID_PATTERN, inputs["dataset"]) is not None,
        "study_dataset_id": isinstance(inputs["study_dataset_id"], str)
        and bool(inputs["study_dataset_id"]),
        "max_len": type(inputs["max_len"]) is int and inputs["max_len"] in MAX_LENS,
        "prior_gpu_seconds": type(prior) in (int, float) and 0 <= prior < CAP_SECONDS,
        "oom_retry_used": type(inputs["oom_retry_used"]) is bool,
        "fit_sha256": _is_hashes(inputs["fit_sha256"])
        and inputs["fit_sha256"].keys() == set(FIT_FILES),
        "base_files": _is_hashes(inputs["base_files"]),
        "base_manifest_sha256": _is_sha256(inputs["base_manifest_sha256"]),
        "numeric_report_sha256": _is_sha256(inputs["numeric_report_sha256"]),
    }
    wrong = [name for name, ok in valid.items() if not ok]
    if wrong:
        raise RecipeError(f"inputs.json has invalid {', '.join(wrong)}")


def _dataset_metadata(dataset_id: str) -> dict:
    # `kaggle datasets create` is private unless --public is passed.
    slug = dataset_id.split("/")[1]
    return {"title": slug, "id": dataset_id, "licenses": [{"name": "other"}]}


def _kernel_metadata(dataset_id: str, placeholder: bool = False) -> dict:
    """The training kernel, or its no-GPU, no-internet, no-source stand-in under the same id."""
    owner, slug = dataset_id.split("/")
    run = not placeholder
    return {
        "id": f"{owner}/{slug}-train",
        "title": f"{slug}-train",
        "code_file": PLACEHOLDER_SCRIPT_FILE if placeholder else SCRIPT,
        "language": "python",
        "kernel_type": "script",
        "is_private": True,
        "enable_gpu": run,
        "enable_internet": run,
        **({"machine_shape": "NvidiaTeslaT4"} if run else {}),
        "dataset_sources": [dataset_id] if run else [],
        "competition_sources": [],
        "kernel_sources": [],
        "model_sources": [],
    }


def stage(
    jsonl_dir: Path,
    out: Path,
    dataset_id: str,
    max_len: int,
    numeric_report: Path,
    base_manifest: Path,
    prior_gpu_seconds: float = 0.0,
    oom_retry_used: bool = False,
) -> None:
    """Copy exactly what goes to Kaggle: the three fit files, their hashes and the script."""
    import laya_runner  # local only: the Kaggle side needs no other file of this repository

    if not re.fullmatch(DATASET_ID_PATTERN, dataset_id):
        raise RecipeError("--dataset-id must be owner/slug (slug of 6 to 40 [a-z0-9-])")
    if max_len not in MAX_LENS:
        raise RecipeError(f"--max-len must come from plan-lengths: one of {MAX_LENS}")
    if not 0 <= prior_gpu_seconds < CAP_SECONDS:
        raise RecipeError("--prior-gpu-seconds must be between 0 and the 9-hour cap")
    data_dir, kernel_dir = Path(out) / "dataset", Path(out) / "kernel"
    fits = [laya_runner.load_role(jsonl_dir, fold, "fit") for fold in FOLDS]
    if len({f.dataset_id for f in fits}) != 1:
        raise RecipeError("fit files come from different datasets")
    numeric_sha256 = laya_runner.load_numeric_report(numeric_report, fits[0].dataset_id)
    base_bytes = Path(base_manifest).read_bytes()
    base = json.loads(base_bytes)
    if (
        not isinstance(base, dict)
        or base.get("revision") != MODEL_REVISION
        or not _is_hashes(base.get("files"))
        or base.keys() & {"fold", "fit_sha256"}
    ):
        raise RecipeError("--base-manifest must be `laya_runner.py manifest` of the pinned base")
    Path(out).mkdir(parents=True, exist_ok=False)
    data_dir.mkdir()
    kernel_dir.mkdir()
    for fit in fits:
        shutil.copyfile(fit.jsonl, data_dir / fit.jsonl.name)
    _write_json(
        data_dir / "inputs.json",
        {
            "dataset": dataset_id,
            "study_dataset_id": fits[0].dataset_id,
            "max_len": max_len,
            "prior_gpu_seconds": prior_gpu_seconds,
            "oom_retry_used": oom_retry_used,
            "fit_sha256": {f.jsonl.name: f.jsonl_sha256 for f in fits},
            "base_files": base["files"],
            "base_manifest_sha256": hashlib.sha256(base_bytes).hexdigest(),
            "numeric_report_sha256": numeric_sha256,
        },
    )
    _write_json(data_dir / "dataset-metadata.json", _dataset_metadata(dataset_id))
    shutil.copyfile(__file__, kernel_dir / SCRIPT)
    _write_json(kernel_dir / "kernel-metadata.json", _kernel_metadata(dataset_id))
    empty_data, empty_kernel = Path(out) / "privacy" / "dataset", Path(out) / "privacy" / "kernel"
    empty_data.mkdir(parents=True)
    empty_kernel.mkdir()
    (empty_data / PLACEHOLDER_FILE).write_text(PLACEHOLDER, encoding="utf-8")
    _write_json(empty_data / "dataset-metadata.json", _dataset_metadata(dataset_id))
    (empty_kernel / PLACEHOLDER_SCRIPT_FILE).write_text(PLACEHOLDER_SCRIPT, encoding="utf-8")
    _write_json(
        empty_kernel / "kernel-metadata.json", _kernel_metadata(dataset_id, placeholder=True)
    )
    preflight(out)


def _check_folder(folder: Path, names: set[str]) -> None:
    if {p.name for p in folder.iterdir()} != names:
        raise RecipeError(f"{folder.parent.name}/{folder.name} must hold exactly {sorted(names)}")
    for path in folder.iterdir():
        if path.is_symlink() or not path.is_file():
            raise RecipeError(f"{path.name} is not a regular file")


def preflight(
    out: Path, remote_dataset: Path | None = None, remote_kernel: Path | None = None
) -> None:
    """Fail unless the staged files are exactly the allowed ones, secret-free and private."""
    data_dir, kernel_dir = Path(out) / "dataset", Path(out) / "kernel"
    empty_data, empty_kernel = Path(out) / "privacy" / "dataset", Path(out) / "privacy" / "kernel"
    _check_folder(data_dir, DATASET_FILES)
    _check_folder(kernel_dir, {SCRIPT, "kernel-metadata.json"})
    _check_folder(empty_data, {PLACEHOLDER_FILE, "dataset-metadata.json"})
    _check_folder(empty_kernel, {PLACEHOLDER_SCRIPT_FILE, "kernel-metadata.json"})
    inputs = _read_json(data_dir / "inputs.json")
    check_inputs(inputs)
    for name in FIT_FILES:
        check_fit_file(data_dir / name)
        if sha256_file(data_dir / name) != inputs["fit_sha256"][name]:
            raise RecipeError(f"{name} changed after staging")
    check_secrets(kernel_dir / SCRIPT)
    dataset_id = inputs["dataset"]
    for folder in (data_dir, empty_data):
        if _read_json(folder / "dataset-metadata.json") != _dataset_metadata(dataset_id):
            raise RecipeError(f"{folder.name}: dataset metadata differs from the staged one")
    if _read_json(kernel_dir / "kernel-metadata.json") != _kernel_metadata(dataset_id):
        raise RecipeError("kernel must be private and read only the staged dataset")
    if (
        _read_json(empty_kernel / "kernel-metadata.json")
        != _kernel_metadata(dataset_id, placeholder=True)
        or (empty_kernel / PLACEHOLDER_SCRIPT_FILE).read_text(encoding="utf-8")
        != PLACEHOLDER_SCRIPT
        or (empty_data / PLACEHOLDER_FILE).read_text(encoding="utf-8") != PLACEHOLDER
    ):
        raise RecipeError("privacy placeholders must be exactly the harmless staged ones")
    # What Kaggle reports back: `datasets metadata` and `kernels pull -m`.
    if remote_dataset is not None:
        remote = _read_json(remote_dataset)
        info = remote.get("info") or remote
        if info.get("isPrivate") is not True or info.get("datasetSlug") != dataset_id.split("/")[1]:
            raise RecipeError("Kaggle does not report this dataset as private")
    if remote_kernel is not None:
        remote = _read_json(remote_kernel)
        ref = str(remote.get("id", "")).lower().split("/")[-2:]
        if remote.get("is_private") is not True or ref != f"{dataset_id}-train".split("/"):
            raise RecipeError("Kaggle does not report this notebook as private")


# --- on Kaggle ----------------------------------------------------------------------------


def run_folds(
    train,
    report: dict,
    *,
    prior_seconds: float = 0.0,
    oom_retry_used: bool = False,
    on_update=lambda: None,
    clock=time.monotonic,
) -> None:
    """Fold 1 first, then 2 and 3, under one 9 GPU-hour budget and one OOM retry.

    ``train(fold, micro_batch, grad_accum, timeout_s)`` returns an exit code. ``report`` is
    filled as the run goes and ``on_update`` called after every attempt, so a failed or killed
    run still records the time spent and whether the retry is gone.
    """
    report.update(
        attempts=[],
        gpu_seconds=prior_seconds,
        cap_seconds=CAP_SECONDS,
        oom_retry_used=oom_retry_used,
    )
    batch = 1 if oom_retry_used else 0
    for fold in FOLDS:
        while True:
            remaining = CAP_SECONDS - report["gpu_seconds"]
            if remaining <= 0:
                raise RecipeError("9 GPU-hour cap reached")
            micro, accum = BATCHES[batch]
            attempt = {"fold": fold, "micro_batch": micro, "grad_accum": accum, "outcome": "failed"}
            report["attempts"].append(attempt)
            start = clock()
            try:
                code = train(fold, micro, accum, remaining)
                if code == 0:
                    attempt["outcome"] = "ok"
                elif code == OOM_EXIT and not batch:
                    attempt["outcome"] = "oom"
                    batch = 1  # stays for later folds: same effective batch, no further retry
                    report["oom_retry_used"] = True
                else:
                    raise RecipeError(f"fold {fold} failed with exit code {code}")
            except subprocess.TimeoutExpired:
                attempt["outcome"] = "cap"
                raise RecipeError("9 GPU-hour cap reached") from None
            finally:
                attempt["seconds"] = clock() - start
                report["gpu_seconds"] += attempt["seconds"]
                on_update()
            if code == 0:
                break


def train_fold(
    base: Path,
    fit: Path,
    out: Path,
    max_len: int,
    micro_batch: int,
    grad_accum: int,
    device: str = "cuda",
) -> int:
    """Child process: check no row would be truncated, then ``laya.train.finetune``."""
    import torch
    from laya.agent import Agent, _fix_tokenizer_config
    from laya.common import encode_text, serialize_state, state_room
    from laya.train import TrainConfig, finetune, read_jsonl
    from transformers import AutoTokenizer

    if out.exists():
        raise RecipeError(f"{out} exists; a fold is never resumed")
    _fix_tokenizer_config(str(base))
    tok = AutoTokenizer.from_pretrained(base / "tokenizer")
    head_max_len = _read_json(base / "rl_agent_config.json").get("head_max_len", 192)
    rows = read_jsonl(str(fit))
    question = rows[0]["questions"]["outcome"]
    room = state_room(tok, Agent._to_internal(question), max_len, head_max_len)
    for number, row in enumerate(rows, 1):
        text = serialize_state(row["state"]).replace(tok.mask_token, " ")
        tokens = len(encode_text(tok, text, add_special_tokens=False)["input_ids"])
        if row["questions"] != {"outcome": question} or tokens > room:
            raise RecipeError(f"{fit.name}:{number}: would be truncated at max_len={max_len}")
    config = TrainConfig(**TRAIN, micro_batch=micro_batch, grad_accum=grad_accum, max_len=max_len)
    try:
        summary = finetune(str(fit), str(base), str(out), config, device=device)
    except torch.cuda.OutOfMemoryError:
        return OOM_EXIT
    if (summary["train_items"], summary["calibration_items"], summary["eval_items"]) != (
        len(rows),
        0,
        0,
    ) or summary["skipped"]:
        raise RecipeError("finetune did not train on exactly the fit rows")
    shutil.rmtree(out / "checkpoint_latest", ignore_errors=True)  # a duplicate of the result
    return 0


def _load_inputs(input_root: Path) -> tuple[Path, dict]:
    found = list(input_root.rglob("inputs.json"))
    if len(found) != 1:
        raise RecipeError(f"expected one inputs.json under {input_root}, found {len(found)}")
    inputs = _read_json(found[0])
    check_inputs(inputs)
    for name in FIT_FILES:
        if sha256_file(found[0].parent / name) != inputs["fit_sha256"][name]:
            raise RecipeError(f"{name} does not match inputs.json")
    return found[0].parent, inputs


def write_report(work: Path, report: dict) -> None:
    """``report.json`` and its sha256, replaced whole so a killed run keeps the last one."""
    target = work / "report.json"
    _write_json(work / "report.json.tmp", report)
    os.replace(work / "report.json.tmp", target)
    (work / "report.json.sha256").write_text(f"{sha256_file(target)}  report.json\n")


def kaggle_run(
    input_root: Path = Path("/kaggle/input"),
    work: Path = Path("/kaggle/working"),
    tmp: Path = Path("/kaggle/tmp"),
) -> None:
    started = time.monotonic()
    report: dict = {"status": "failed", "revision": MODEL_REVISION, "laya": LAYA_VERSION}
    try:
        data_dir, inputs = _load_inputs(input_root)
        report["inputs"] = inputs
        report["oom_retry_used"] = inputs["oom_retry_used"]
        gpus = subprocess.run(
            ["nvidia-smi", "--query-gpu=name", "--format=csv,noheader"],
            capture_output=True,
            text=True,
            check=True,
        ).stdout.splitlines()
        if not gpus or "T4" not in gpus[0]:
            raise RecipeError(f"needs a T4, found {gpus[:1]}")
        report["gpu"] = gpus[0]
        subprocess.run(
            [sys.executable, "-m", "pip", "install", "-q", f"laya=={LAYA_VERSION}"], check=True
        )
        from huggingface_hub import snapshot_download
        from laya.agent import _fix_tokenizer_config

        base = tmp / "base"
        snapshot_download(
            MODEL_REPO,
            revision=MODEL_REVISION,
            local_dir=base,
            allow_patterns=list(CHECKPOINT_PATTERNS),
        )
        # The local manifest hashed the base after this same fix, so apply it before comparing.
        _fix_tokenizer_config(str(base))
        report["base_sha256"] = checkpoint_hashes(base)
        if report["base_sha256"] != inputs["base_files"]:
            raise RecipeError("downloaded base differs from the local base manifest")

        def train(fold: int, micro: int, accum: int, timeout: float) -> int:
            fit = data_dir / f"fold_{fold}_fit.jsonl"
            out = work / f"fold_{fold}"
            shutil.rmtree(out, ignore_errors=True)  # partial output of this run's OOM attempt
            command = [sys.executable, str(Path(__file__).resolve()), "train-fold"]
            command += ["--base", str(base), "--fit", str(fit), "--out", str(out)]
            command += ["--max-len", str(inputs["max_len"])]
            command += ["--micro-batch", str(micro), "--grad-accum", str(accum)]
            env = {**os.environ, "CUDA_VISIBLE_DEVICES": "0"}  # one T4
            code = subprocess.run(command, env=env, timeout=timeout).returncode
            if code == 0:  # saved now, so a later fold's failure does not lose this one
                _write_json(
                    work / f"fold_{fold}.manifest.json",
                    {
                        "revision": MODEL_REVISION,
                        "files": checkpoint_hashes(out),
                        "fold": fold,
                        "fit_sha256": inputs["fit_sha256"][fit.name],
                        "max_len": inputs["max_len"],
                        "train_report_sha256": sha256_file(out / "train_report.json"),
                    },
                )
            return code

        # Install and download hold the GPU too, so they count against the cap.
        prior = inputs["prior_gpu_seconds"] + time.monotonic() - started
        report.update(gpu_seconds=prior, attempts=[])
        write_report(work, report)
        run_folds(
            train,
            report,
            prior_seconds=prior,
            oom_retry_used=inputs["oom_retry_used"],
            on_update=lambda: write_report(work, report),
        )
        report["status"] = "ok"
    except BaseException as error:
        report["error"] = f"{type(error).__name__}: {error}"
        raise
    finally:
        if "inputs" in report and "attempts" not in report:  # setup failed: still GPU time
            prior = report["inputs"]["prior_gpu_seconds"]
            report["gpu_seconds"] = prior + time.monotonic() - started
        write_report(work, report)


def main(argv: list[str] | None = None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if not argv:
        kaggle_run()
        return 0
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0], allow_abbrev=False)
    sub = parser.add_subparsers(dest="command", required=True)
    pack = sub.add_parser("stage", allow_abbrev=False)
    pack.add_argument("--jsonl-dir", type=Path, required=True)
    pack.add_argument("--dataset-id", required=True)
    pack.add_argument("--max-len", type=int, required=True)
    pack.add_argument("--out", type=Path, required=True)
    pack.add_argument("--numeric-report", type=Path, required=True)
    pack.add_argument("--base-manifest", type=Path, required=True)
    pack.add_argument("--prior-gpu-seconds", type=float, default=0.0)
    pack.add_argument("--oom-retry-used", action="store_true")
    check = sub.add_parser("preflight", allow_abbrev=False)
    check.add_argument("--stage", type=Path, required=True)
    check.add_argument("--remote-dataset", type=Path)
    check.add_argument("--remote-kernel", type=Path)
    child = sub.add_parser("train-fold", allow_abbrev=False)
    for name in ("--base", "--fit", "--out"):
        child.add_argument(name, type=Path, required=True)
    for name in ("--max-len", "--micro-batch", "--grad-accum"):
        child.add_argument(name, type=int, required=True)
    args = parser.parse_args(argv)
    if args.command == "train-fold":
        return train_fold(
            args.base, args.fit, args.out, args.max_len, args.micro_batch, args.grad_accum
        )
    try:
        if args.command == "stage":
            stage(
                args.jsonl_dir,
                args.out,
                args.dataset_id,
                args.max_len,
                args.numeric_report,
                args.base_manifest,
                args.prior_gpu_seconds,
                args.oom_retry_used,
            )
        else:
            preflight(args.stage, args.remote_dataset, args.remote_kernel)
    except (RecipeError, OSError, ValueError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    print("preflight ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
