"""Build deterministic fold-aware ``laya-train`` JSONL from a dataset directory.

The dataset is the set of files ``cryptobot dataset build`` writes: features, labels, folds
and the point-in-time text sidecar. Token name and symbol are untrusted text: control
characters are removed and length is capped before they enter ``state``.

    uv run python laya_dataset.py --dataset <dataset dir> --out <out dir>
"""

from __future__ import annotations

import argparse
import json
import math
import unicodedata
from dataclasses import dataclass
from pathlib import Path

import pyarrow.parquet as pq

KEY_COLUMNS = ("row_id", "pair", "age_index", "decision_ms")
TRAIN_CLASSES = ("win", "loss", "unsellable")
EXCLUDED_CLASSES = ("no_fill", "unknown")
ROLES = ("train", "valid")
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
    for required in ("features.parquet", "labels.parquet", "folds.parquet", "text.parquet"):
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
    pairs = features["pair"].to_pylist()
    age_index = features["age_index"].to_pylist()
    decision_ms = features["decision_ms"].to_pylist()
    labels_col = labels["class"].to_pylist()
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


def build_laya_dataset(dataset_dir: Path, out_dir: Path) -> dict:
    rows, folds = load_dataset(dataset_dir)
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    report: dict = {
        "rows": len(rows),
        "excluded": {name: 0 for name in EXCLUDED_CLASSES},
        "folds": {},
        "files": {},
    }
    for row in rows:
        if row.label in EXCLUDED_CLASSES:
            report["excluded"][row.label] += 1

    for fold in sorted(folds):
        report["folds"][str(fold)] = {}
        for role in ROLES:
            ids = sorted(folds[fold][role])
            trainable: list[Row] = []
            classes = {c: 0 for c in TRAIN_CLASSES}
            excluded = {c: 0 for c in EXCLUDED_CLASSES}
            with_text = 0
            for row_id in ids:
                row = rows[row_id]
                if row.label in EXCLUDED_CLASSES:
                    excluded[row.label] += 1
                    continue
                classes[row.label] += 1
                if (
                    sanitize_text(row.token_name) != MISSING_TEXT
                    or sanitize_text(row.token_symbol) != MISSING_TEXT
                ):
                    with_text += 1
                trainable.append(row)
            path = out_dir / f"fold_{fold}_{role}.jsonl"
            lines = [
                json.dumps(_case(row), ensure_ascii=False, sort_keys=True)
                for row in sorted(trainable, key=lambda r: r.row_id)
            ]
            path.write_text("\n".join(lines) + ("\n" if lines else ""), encoding="utf-8")
            report["files"][f"{fold}_{role}"] = str(path)
            report["folds"][str(fold)][role] = {
                "items": len(trainable),
                "with_text": with_text,
                "classes": classes,
                "excluded": excluded,
            }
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
