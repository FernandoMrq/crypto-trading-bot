"""Build H4 v2 fit, calibration and validation JSONL with ordered identity sidecars.

The dataset is the set of files ``cryptobot dataset build`` writes: features, labels, folds
and the point-in-time text sidecar. Token name and symbol are untrusted text: control
characters are removed and length is capped before they enter ``state``.

    uv run python laya_dataset.py --dataset <dataset dir> --out <out dir>
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import subprocess
import unicodedata
from collections import Counter
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path

import pyarrow.parquet as pq

REPO_ROOT = Path(__file__).resolve().parents[1]
FROZEN_CONFIG_SHA256 = {
    "config/features.toml": "2fd6b168681a8bc7bd3a98458f9ede7c9822574394d34b07d30595cddaf9dce0",
    "config/labels.toml": "49b08aa8517f909658925cc5641d2c1930b7e8d83f9929cf0e2fc3179a7a3d89",
    "config/strategies.toml": "8d3f8be1c208f7c598f2c4dd1a2cea7cdba658fcc840b67781a7c949287f8524",
    "config/sim.toml": "faf35ab8ff014962b48fee5a5a4252e5c070ac35d52a438239773bc352f5183f",
    "config/holdout.toml": "cf83403dd7872f1c9ca829c32408ae6d16e3335e2fe83f4f22eedabeb1c45d74",
    "config/risk.toml": "9d3d9be9697a7be71c63e64873bd12abf7ff00f96992c7f6da663eee3a9c77e7",
    "config/alerts.toml": "0e14aa6fd35c6b441e2f68a2ffdfa378fbbf7daf27dfe3971f9c27bb6dddc952",
}
H4_START_MS = 1797897600000
H4_FIRST_END_MS = 1799712000000
H4_RETRY_END_MS = 1800316800000
H4_ALLOWED_RANGES = {(H4_START_MS, H4_FIRST_END_MS), (H4_START_MS, H4_RETRY_END_MS)}
INPUT_FILES = ("features.parquet", "labels.parquet", "folds.parquet", "text.parquet")
KEY_COLUMNS = ("row_id", "pair", "age_index", "decision_ms")
TRAIN_CLASSES = ("win", "loss", "unsellable")
EXCLUDED_CLASSES = ("no_fill", "unknown")
ROLES = ("train", "valid")
H4_ROLES = ("fit", "calibration", "valid")
H4_EMBARGO_MS = 31 * 60_000
H4_CALIBRATION_TAIL = 0.20
H4_MIN_FIT = 5_000
H4_MIN_CALIBRATION = 500
H4_MIN_VALIDATION = 1_000
TEXT_CAP = 64
MISSING_TEXT = "<missing>"
QUESTION_ID = "outcome"
QUESTION = {
    "type": "choice",
    "instructions": "What happened after buying this new BSC token at its decision point?",
    "criteria": {
        "win": "the standard buy and exits closed with positive net BNB",
        "loss": "the standard buy and exits closed with zero or negative net BNB",
        "unsellable": "the position could not be sold within the horizon",
    },
}


class LayaDatasetError(ValueError):
    """The dataset breaks an invariant required for an honest Laya JSONL."""


@dataclass(frozen=True)
class Row:
    row_id: int
    pair: str
    age_index: int
    decision_ms: int
    features: tuple[tuple[str, float | None], ...]
    label: str
    token_name: str | None
    token_symbol: str | None
    net_bnb: float | None = None


def sanitize_text(value: str | None, cap: int = TEXT_CAP) -> str:
    """Untrusted token text with control characters removed and length capped."""
    if value is None:
        return MISSING_TEXT
    cleaned = "".join(
        " " if unicodedata.category(ch).startswith("C") else ch for ch in value
    )
    cleaned = " ".join(cleaned.split())
    if not cleaned:
        return MISSING_TEXT
    return cleaned[:cap]


def _fmt_feature(value: float | None) -> str:
    if value is None:
        return "missing"
    try:
        number = float(value)
    except (TypeError, ValueError):
        return "missing"
    if not math.isfinite(number):
        return "missing"
    return f"{number:.6g}"


def render_state(row: Row, name_cap: int = TEXT_CAP) -> str:
    """Compact text of point-in-time facts only (never labels, net or fold roles)."""
    name = sanitize_text(row.token_name, name_cap)
    symbol = sanitize_text(row.token_symbol, name_cap)
    features = "; ".join(
        f"{key}={_fmt_feature(value)}" for key, value in row.features
    )
    return (
        f"token_name={name}; token_symbol={symbol}; pair={row.pair}; "
        f"age_index={row.age_index}; features: {features}"
    )


def _ids(name: str, values: list[int], rows: int, *, allow_subset: bool) -> list[int]:
    if allow_subset:
        if any(not isinstance(v, int) or v < 0 or v >= rows for v in values):
            raise LayaDatasetError(f"{name}.parquet has row ids outside 0..{rows - 1}")
        if len(set(values)) != len(values):
            raise LayaDatasetError(f"{name}.parquet has duplicate row ids")
        return values
    if values != list(range(rows)):
        raise LayaDatasetError(
            f"{name}.parquet row ids must be 0..{rows - 1} in order"
        )
    return values


def _jsonable(value):
    if value is None:
        return None
    if isinstance(value, float) and math.isnan(value):
        return None
    return value


def load_dataset(dataset_dir: Path) -> tuple[list[Row], dict[int, dict[str, list[int]]]]:
    dataset_dir = Path(dataset_dir)
    for required in INPUT_FILES:
        path = dataset_dir / required
        if not path.is_file():
            raise LayaDatasetError(f"missing {required} in {dataset_dir}")
    features = pq.read_table(dataset_dir / "features.parquet")
    labels = pq.read_table(dataset_dir / "labels.parquet")
    folds_table = pq.read_table(dataset_dir / "folds.parquet")
    text = pq.read_table(dataset_dir / "text.parquet")

    for column in ("row_id", "pair", "age_index", "decision_ms"):
        if column not in features.column_names:
            raise LayaDatasetError(f"features.parquet is missing {column}")
    for column in ("row_id", "class"):
        if column not in labels.column_names:
            raise LayaDatasetError(f"labels.parquet is missing {column}")
    for column in ("row_id", "token_name", "token_symbol"):
        if column not in text.column_names:
            raise LayaDatasetError(f"text.parquet is missing {column}")
    for column in ("row_id", "fold", "role"):
        if column not in folds_table.column_names:
            raise LayaDatasetError(f"folds.parquet is missing {column}")

    rows = features.num_rows
    if labels.num_rows != rows or text.num_rows != rows:
        raise LayaDatasetError(
            "features, labels and text must have the same number of rows"
        )
    feature_ids = _ids("features", features["row_id"].to_pylist(), rows, allow_subset=False)
    label_ids = _ids("labels", labels["row_id"].to_pylist(), rows, allow_subset=False)
    text_ids = _ids("text", text["row_id"].to_pylist(), rows, allow_subset=False)
    if not (feature_ids == label_ids == text_ids):
        raise LayaDatasetError("features, labels and text row ids do not match")

    feature_names = [n for n in features.column_names if n not in KEY_COLUMNS]
    forbidden = {"class", "label", "net_bnb", "horizon_end_ms", "fold", "role", "expected"}
    if forbidden.intersection(feature_names):
        raise LayaDatasetError("features.parquet contains outcome or fold metadata")
    pairs = features["pair"].to_pylist()
    age_index = features["age_index"].to_pylist()
    decision_ms = features["decision_ms"].to_pylist()
    labels_col = labels["class"].to_pylist()
    nets = labels["net_bnb"].to_pylist() if "net_bnb" in labels.column_names else [None] * rows
    names = text["token_name"].to_pylist()
    symbols = text["token_symbol"].to_pylist()
    columns = {
        name: features[name].to_pylist() for name in feature_names
    }
    loaded: list[Row] = []
    for i in range(rows):
        label = labels_col[i]
        if label not in TRAIN_CLASSES and label not in EXCLUDED_CLASSES:
            raise LayaDatasetError(f"row {i} has an unknown class {label!r}")
        net = _jsonable(nets[i])
        if net is not None and (not isinstance(net, (float, int)) or not math.isfinite(net)):
            raise LayaDatasetError(f"row {i} has invalid net_bnb")
        loaded.append(
            Row(
                row_id=i,
                pair=pairs[i],
                age_index=int(age_index[i]),
                decision_ms=int(decision_ms[i]),
                features=tuple(
                    (n, _jsonable(columns[n][i])) for n in feature_names
                ),
                label=label,
                token_name=names[i],
                token_symbol=symbols[i],
                net_bnb=float(net) if net is not None else None,
            )
        )

    fold_ids = folds_table["row_id"].to_pylist()
    roles = folds_table["role"].to_pylist()
    fold_numbers = folds_table["fold"].to_pylist()
    folds: dict[int, dict[str, list[int]]] = {}
    fold_seen: dict[tuple[int, int], str] = {}
    for fold, row_id, role in zip(fold_numbers, fold_ids, roles, strict=True):
        if not isinstance(row_id, int) or row_id < 0 or row_id >= rows:
            raise LayaDatasetError(f"folds.parquet has row id {row_id!r} outside 0..{rows - 1}")
        if role not in ROLES:
            raise LayaDatasetError(f"fold {fold} row {row_id} has invalid role {role!r}")
        key = (int(fold), row_id)
        if key in fold_seen:
            raise LayaDatasetError(
                f"fold {fold} row {row_id} appears twice ({fold_seen[key]} and {role})"
            )
        fold_seen[key] = role
        folds.setdefault(int(fold), {"train": [], "valid": []})[role].append(row_id)
    return loaded, folds


def _case(row: Row) -> dict:
    return {
        "state": render_state(row),
        "questions": {QUESTION_ID: QUESTION},
        "expected": {QUESTION_ID: row.label},
    }


def _has_text(row: Row) -> bool:
    return any(sanitize_text(value) != MISSING_TEXT for value in (row.token_name, row.token_symbol))


def _purge(earlier: list[Row], later: list[Row]) -> list[Row]:
    if not later:
        return earlier
    cutoff = later[0].decision_ms - H4_EMBARGO_MS
    pairs = {row.pair for row in later}
    return [row for row in earlier if row.decision_ms <= cutoff and row.pair not in pairs]


def _h4_splits(dataset_dir: Path) -> tuple[list[Row], dict[int, dict[str, list[int]]], dict]:
    """Compute IDs and audit counts from the same loaded rows used for export."""
    rows, folds = load_dataset(dataset_dir)
    eligible = {r.row_id for r in rows if r.label in TRAIN_CLASSES and _has_text(r)}
    counts = Counter(r.label for r in rows)
    report = {
        "rows": len(rows),
        "with_text": len(eligible),
        "excluded": {c: counts[c] for c in EXCLUDED_CLASSES},
        "excluded_labels": {},
        "folds": {},
    }
    report["excluded"]["missing_text"] = sum(counts[c] for c in TRAIN_CLASSES) - len(eligible)
    splits = {}
    for fold, roles in sorted(folds.items()):
        # Non-trainable labels have no fit/calibration assignment.
        excluded = {}
        report["excluded_labels"][str(fold)] = excluded
        trainable = {}
        for role, ids in roles.items():
            counts = Counter(rows[i].label for i in ids)
            excluded[role] = {c: counts[c] for c in EXCLUDED_CLASSES}
            trainable[role] = sorted(
                (rows[i] for i in ids if rows[i].label in TRAIN_CLASSES),
                key=lambda r: (r.decision_ms, r.row_id),
            )
        train, valid = trainable["train"], trainable["valid"]
        cut = len(train) - math.ceil(len(train) * H4_CALIBRATION_TAIL)
        while cut > 0 and train[cut - 1].decision_ms == train[cut].decision_ms:
            cut -= 1
        fit, calibration = train[:cut], train[cut:]
        kept = {
            "fit": _purge(_purge(fit, calibration), valid),
            "calibration": _purge(calibration, valid),
            "valid": valid,
        }
        splits[fold] = {}
        stats = {}
        report["folds"][str(fold)] = stats
        for role, original in zip(H4_ROLES, (fit, calibration, valid), strict=True):
            ids = [r.row_id for r in kept[role] if r.row_id in eligible]
            splits[fold][role] = ids
            counts = Counter(rows[i].label for i in ids)
            stats[role] = {
                "items": len(ids),
                "with_text": len(ids),
                "classes": {c: counts[c] for c in TRAIN_CLASSES},
                "excluded": {"missing_text": len(kept[role]) - len(ids)},
                "purged": len(original) - len(kept[role]),
            }
    return rows, splits, report


def h4_splits(dataset_dir: Path) -> dict[int, dict[str, list[int]]]:
    """Return H4 v2 eligible row IDs per original fold and fit/calibration/valid role.

    Exclude no_fill and unknown before splitting. Only win/loss/unsellable rows
    participate in time and pair purges or receive scores.
    Order is (decision_ms, row_id). Reserve the latest 20% of trainable training rows,
    rounding up and moving all boundary ties into calibration. At fit|calibration and
    then train|valid, drop earlier rows sharing any later pair or with decision_ms
    greater than later_start - H4_EMBARGO_MS (exactly 31 minutes is allowed).
    Only then require a sanitized name or symbol. Empty later roles impose no purge.
    The caller checks H4_MIN_FIT, H4_MIN_CALIBRATION, H4_MIN_VALIDATION and classes.
    """
    return _h4_splits(dataset_dir)[1]


def _write_role(path: Path, identity: dict, rows: list[Row], ids: list[int]) -> dict:
    digest = hashlib.sha256()
    entries = []
    with path.open("wb") as stream:
        for i in ids:
            row = rows[i]
            case = _case(row)
            line = (json.dumps(case, ensure_ascii=False, sort_keys=True) + "\n").encode("utf-8")
            stream.write(line)
            digest.update(line)
            entries.append(
                {
                    **identity,
                    "row_id": i,
                    "state_sha256": hashlib.sha256(case["state"].encode("utf-8")).hexdigest(),
                    "pair": row.pair,
                    "decision_ms": row.decision_ms,
                    "label": row.label,
                    "net_bnb": row.net_bnb,
                }
            )

    files = {"jsonl": path.name, "jsonl_sha256": digest.hexdigest()}
    sidecar = path.with_suffix(".sidecar.json")
    data = json.dumps({**identity, **files, "rows": entries}, sort_keys=True).encode("utf-8")
    sidecar.write_bytes(data)
    return {**files, "sidecar": sidecar.name, "sidecar_sha256": hashlib.sha256(data).hexdigest()}


def sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def _repo_state() -> tuple[str, bool]:
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=REPO_ROOT, text=True)
    status = subprocess.check_output(["git", "status", "--porcelain"], cwd=REPO_ROOT)
    return commit.strip(), bool(status)


def provenance(dataset_dir: Path) -> dict:
    """Recompute the frozen dataset and configuration identity at build and evaluation."""
    summary_path = dataset_dir / "summary.json"
    if not summary_path.is_file():
        raise LayaDatasetError(f"missing {summary_path}")
    summary = json.loads(summary_path.read_bytes())
    if not isinstance(summary, dict) or summary.get("dataset_id") != dataset_dir.name:
        raise LayaDatasetError(f"{summary_path}: dataset_id mismatch")
    bounds = {key: summary.get(key) for key in ("from_ms", "to_ms")}
    if (
        any(type(v) is not int for v in bounds.values())
        or bounds["from_ms"] >= bounds["to_ms"]
        or (bounds["from_ms"], bounds["to_ms"]) not in H4_ALLOWED_RANGES
    ):
        raise LayaDatasetError(f"{summary_path}: invalid frozen range")
    for name, expected in FROZEN_CONFIG_SHA256.items():
        if not (REPO_ROOT / name).is_file() or sha256(REPO_ROOT / name) != expected:
            raise LayaDatasetError(f"frozen config mismatch: {name}")
    return {
        "protocol": "H4 v2",
        "dataset_id": dataset_dir.name,
        "source_dataset": str(dataset_dir),
        "range": bounds,
        "input_sha256": {
            name: sha256(dataset_dir / name) for name in ("summary.json", *INPUT_FILES)
        },
        "config_sha256": FROZEN_CONFIG_SHA256.copy(),
    }


def build_laya_dataset(dataset_dir: Path, out_dir: Path) -> dict:
    """Write H4 v2 cases, identity sidecars and a bounded manifest of hashes and counts."""
    dataset_dir = Path(dataset_dir).resolve()
    rows, splits, report = _h4_splits(dataset_dir)
    report.update(provenance(dataset_dir))
    commit, dirty = _repo_state()
    if dirty:
        raise LayaDatasetError("repository worktree is dirty; commit before building")
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    report.update(
        repo_commit=commit,
        repo_dirty=dirty,
        created_utc=datetime.now(UTC).isoformat(),
        files={},
    )
    for fold, roles in splits.items():
        for role, ids in roles.items():
            path = out_dir / f"fold_{fold}_{role}.jsonl"
            identity = {"dataset_id": dataset_dir.name, "fold": fold, "role": role}
            report["folds"][str(fold)][role].update(_write_role(path, identity, rows, ids))
            report["files"][f"{fold}_{role}"] = str(path)
    (out_dir / "manifest.json").write_text(
        json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    return report


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--dataset", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args(argv)
    report = build_laya_dataset(args.dataset, args.out)
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
