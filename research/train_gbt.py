"""Walk-forward training, calibration and ONNX export of the signal model.

Reads only the files `cryptobot dataset build` writes (features, labels, folds, summary);
it never recomputes a feature. One model per fold: trained on the fold's train rows,
scored on its validation block. `no_fill` and `unknown` rows are not trained on (a buy
was not possible, or the outcome is open): a row is positive when its class is `win`, and
`unsellable` is a negative.

    uv run python train_gbt.py train --dataset <dataset dir> --out artifacts
    uv run python train_gbt.py train --dataset <dataset dir> --progress
    uv run python train_gbt.py fixture --out ../crates/model/tests/fixtures
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from dataclasses import dataclass
from pathlib import Path

import lightgbm as lgb
import numpy as np
import onnx
import onnxmltools
import onnxruntime as ort
import pyarrow.parquet as pq
import sklearn
from onnxmltools.convert.common.data_types import FloatTensorType

import calibration as cal

KEY_COLUMNS = ("row_id", "pair", "age_index", "decision_ms")
TRAIN_CLASSES = ("win", "loss", "unsellable")
ALL_CLASSES = ("win", "loss", "unsellable", "no_fill", "unknown")
REQUIRED_FEATURES = ("liquidity_bnb", "age_blocks")
RANGE_MARGIN = 0.10
# Decided before looking at results: positive expected value after costs, and a floor of
# "more likely than not". The strategy's own config carries the values it actually uses.
THRESHOLDS = {"min_probability": 0.5, "min_expected_value_bnb": 0.0}
ONNX_TOLERANCE = 1e-5
# tract evaluates a tree ensemble in time roughly quadratic in the tree count (measured: 25
# trees 19 us, 100 trees 225 us, 200 trees 865 us at 8 leaves), so the grid stops at 100
# trees to keep the 99th percentile of one prediction well under 1 ms.
MAX_TREES = 100
GRID = [
    {"num_leaves": leaves, "n_estimators": trees, "min_child_samples": child, "learning_rate": lr}
    for leaves in (4, 8)
    for trees in (60, MAX_TREES)
    for child in (10, 30)
    for lr in (0.05, 0.1)
]


class DatasetError(ValueError):
    """The dataset breaks a rule that keeps training honest (time order, folds, identity)."""


@dataclass(frozen=True)
class Dataset:
    dataset_id: str
    manifest_sha256: str
    embargo_ms: int
    feature_names: list[str]
    x: np.ndarray  # float32, NaN where a feature is missing
    decision_ms: np.ndarray
    classes: np.ndarray
    net_bnb: np.ndarray
    folds: dict[int, np.ndarray]  # fold -> per-row role: 0 none, 1 train, 2 valid


def load_dataset(path: Path) -> Dataset:
    summary = json.loads((path / "summary.json").read_text())
    feats = pq.read_table(path / "features.parquet")
    labels = pq.read_table(path / "labels.parquet")
    folds = pq.read_table(path / "folds.parquet")
    meta = pq.ParquetFile(path / "features.parquet").metadata.metadata or {}
    canonical = meta.get(b"cryptobot.feature_manifest", b"")
    manifest_sha = hashlib.sha256(canonical).hexdigest()
    if manifest_sha != summary["feature_manifest_sha256"] or manifest_sha.encode() != meta.get(
        b"cryptobot.feature_manifest_sha256"
    ):
        raise DatasetError("the feature manifest hash does not match the dataset summary")
    names = [n for n in feats.schema.names if n not in KEY_COLUMNS]
    rows = feats.num_rows
    if labels["row_id"].to_pylist() != list(range(rows)) or feats["row_id"].to_pylist() != list(
        range(rows)
    ):
        raise DatasetError("row ids must be 0..n in the same order in features and labels")
    decision_ms = feats["decision_ms"].to_numpy()
    if np.any(np.diff(decision_ms) < 0):
        raise DatasetError("rows are not in time order: a shuffled dataset cannot be trained on")
    x = np.column_stack(
        [feats[n].to_numpy(zero_copy_only=False).astype(np.float32) for n in names]
        or [np.empty((rows, 0), dtype=np.float32)]
    )
    roles = {"train": 1, "valid": 2}
    by_fold: dict[int, np.ndarray] = {}
    for row_id, fold, role in zip(
        folds["row_id"].to_pylist(),
        folds["fold"].to_pylist(),
        folds["role"].to_pylist(),
        strict=True,
    ):
        by_fold.setdefault(fold, np.zeros(rows, dtype=np.int8))[row_id] = roles[role]
    ds = Dataset(
        dataset_id=summary["dataset_id"],
        manifest_sha256=manifest_sha,
        embargo_ms=int(summary["embargo_ms"]),
        feature_names=names,
        x=x,
        decision_ms=decision_ms,
        classes=np.array(labels["class"].to_pylist()),
        net_bnb=labels["net_bnb"].to_numpy(),
        folds=by_fold,
    )
    for fold, role in ds.folds.items():
        train, valid = ds.decision_ms[role == 1], ds.decision_ms[role == 2]
        if len(train) and len(valid) and valid.min() - train.max() < ds.embargo_ms:
            raise DatasetError(f"fold {fold}: training rows come within the embargo of validation")
    return ds


def class_counts(classes: np.ndarray) -> dict[str, int]:
    return {c: int(np.sum(classes == c)) for c in ALL_CLASSES}


def lgb_params(hp: dict, seed: int) -> dict:
    return {
        "objective": "binary",
        "learning_rate": 0.05,  # overridden by the grid
        "subsample": 0.8,
        "subsample_freq": 1,
        "colsample_bytree": 0.8,
        "reg_lambda": 1.0,
        "random_state": seed,
        "deterministic": True,
        "force_row_wise": True,
        "n_jobs": 1,
        "verbose": -1,
        **hp,
    }


def trainable(ds: Dataset, fold: int, role: int) -> np.ndarray:
    return np.flatnonzero((ds.folds[fold] == role) & np.isin(ds.classes, TRAIN_CLASSES))


def fit(ds: Dataset, rows: np.ndarray, hp: dict, seed: int) -> lgb.LGBMClassifier:
    y = (ds.classes[rows] == "win").astype(int)
    return lgb.LGBMClassifier(**lgb_params(hp, seed)).fit(ds.x[rows], y)


def positive_scores(model: lgb.LGBMClassifier, x: np.ndarray) -> np.ndarray:
    return model.predict_proba(x)[:, 1]


def to_onnx(model: lgb.LGBMClassifier, n_features: int) -> onnx.ModelProto:
    proto = onnxmltools.convert_lightgbm(
        model,
        initial_types=[("features", FloatTensorType([None, n_features]))],
        zipmap=False,
        target_opset=15,
    )
    proto.graph.name = "signal_model"  # the converter's random name would change the bytes
    return proto


def onnx_scores(proto: onnx.ModelProto, x: np.ndarray) -> np.ndarray:
    options = ort.SessionOptions()
    options.log_severity_level = 3  # the label output's static shape warning is noise
    session = ort.InferenceSession(proto.SerializeToString(), options)
    return session.run(None, {"features": x.astype(np.float32)})[1][:, 1].astype(np.float64)


def input_ranges(x: np.ndarray, names: list[str]) -> dict[str, list[float] | None]:
    """Training min and max per feature; null for a feature the training rows never had."""
    out: dict[str, list[float] | None] = {}
    for i, name in enumerate(names):
        col = x[:, i]
        col = col[~np.isnan(col)]
        out[name] = [float(col.min()), float(col.max())] if len(col) else None
    return out


def library_versions() -> dict[str, str]:
    return {
        "python": sys.version.split()[0],
        "lightgbm": lgb.__version__,
        "numpy": np.__version__,
        "scikit-learn": sklearn.__version__,
        "onnx": onnx.__version__,
        "onnxmltools": onnxmltools.__version__,
        "onnxruntime": ort.__version__,
    }


def write_model(
    out: Path,
    proto: onnx.ModelProto,
    card: dict,
) -> dict:
    """Writes model.onnx and model.json (no timestamps: the same inputs give the same bytes)."""
    out.mkdir(parents=True, exist_ok=True)
    blob = proto.SerializeToString()
    (out / "model.onnx").write_bytes(blob)
    onnx_sha = hashlib.sha256(blob).hexdigest()
    card = {**card, "onnx_sha256": onnx_sha}
    card["model_id"] = f"gbt-{card['dataset_id'][:8]}-f{card['fold']}-{onnx_sha[:8]}"
    (out / "model.json").write_text(json.dumps(card, indent=2, sort_keys=True) + "\n")
    return card


def evaluate(
    scores: np.ndarray,
    calibrated: np.ndarray,
    y: np.ndarray,
    net: np.ndarray,
    win_mean: float,
    lose_mean: float,
) -> dict:
    precision, k = cal.precision_at_top_decile(scores, y)
    top = np.argsort(-scores, kind="stable")[:k]
    ev = calibrated * win_mean + (1 - calibrated) * lose_mean
    passing = (ev > THRESHOLDS["min_expected_value_bnb"]) & (
        calibrated >= THRESHOLDS["min_probability"]
    )
    return {
        "rows": int(len(y)),
        "positives": int(y.sum()),
        "base_rate": float(y.mean()) if len(y) else 0.0,
        "brier_base_rate_only": cal.brier(np.full(len(y), y.mean()), y),
        "brier_raw": cal.brier(scores, y),
        "brier_calibrated": cal.brier(calibrated, y),
        "ece_raw": cal.ece(scores, y),
        "ece_calibrated": cal.ece(calibrated, y),
        "precision_top_decile": precision,
        "top_decile_rows": k,
        "top_decile_mean_net_bnb": float(net[top].mean()),
        "mean_net_bnb_all": float(net.mean()),
        "rows_passing_thresholds": int(passing.sum()),
        "passing_mean_net_bnb": float(net[passing].mean()) if passing.any() else None,
        "reliability_calibrated": cal.reliability(calibrated, y),
    }


def progress_line(step: int, done: int, total: int, **extra: float) -> None:
    """One `--progress` line on stderr: step 1 tries the grid, step 2 writes the folds."""
    line = {"step": step, "steps": 2, "done": done, "total": total, **extra}
    print(json.dumps(line, separators=(",", ":")), file=sys.stderr, flush=True)


def train(ds: Dataset, out_dir: Path, seed: int, progress: bool = False) -> dict:
    """Trains every fold, picks hyperparameters on validation blocks, writes the artifacts."""
    n_features = len(ds.feature_names)
    split = {}
    for fold in ds.folds:
        valid = trainable(ds, fold, 2)
        split[fold] = (trainable(ds, fold, 1), valid[: len(valid) // 2], valid[len(valid) // 2 :])
    # Hyperparameters: lowest log loss on the first (calibration) half of each validation block.
    # The second half is never used to choose anything.
    grid_results = []
    total = len(GRID) + len(split)
    for done, hp in enumerate(GRID, 1):
        losses = []
        for train_rows, calib_rows, _ in split.values():
            model = fit(ds, train_rows, hp, seed)
            y = (ds.classes[calib_rows] == "win").astype(int)
            losses.append(cal.log_loss(positive_scores(model, ds.x[calib_rows]), y))
        grid_results.append({"hyperparameters": hp, "mean_log_loss": float(np.mean(losses))})
        if progress:
            progress_line(1, done, total, error=grid_results[-1]["mean_log_loss"])
    best = min(grid_results, key=lambda r: r["mean_log_loss"])["hyperparameters"]

    fold_reports = []
    folds = enumerate(sorted(split.items()), len(GRID) + 1)
    for done, (fold, (train_rows, calib_rows, eval_rows)) in folds:
        model = fit(ds, train_rows, best, seed)
        y_cal = (ds.classes[calib_rows] == "win").astype(int)
        y_eval = (ds.classes[eval_rows] == "win").astype(int)
        proto = to_onnx(model, n_features)
        raw_cal = onnx_scores(proto, ds.x[calib_rows])
        raw_eval = onnx_scores(proto, ds.x[eval_rows])
        drift = float(np.max(np.abs(raw_eval - positive_scores(model, ds.x[eval_rows]))))
        if drift > ONNX_TOLERANCE:
            raise RuntimeError(f"fold {fold}: ONNX differs from LightGBM by {drift}")
        calibrator, selection = cal.choose_calibrator(raw_cal, y_cal)
        net_train = ds.net_bnb[train_rows]
        won = ds.classes[train_rows] == "win"
        win_mean, lose_mean = float(net_train[won].mean()), float(net_train[~won].mean())
        card = write_model(
            out_dir / ds.dataset_id[:12] / f"fold_{fold}",
            proto,
            {
                "schema_version": 1,
                "dataset_id": ds.dataset_id,
                "fold": fold,
                "feature_manifest_sha256": ds.manifest_sha256,
                "features": ds.feature_names,
                "required_features": list(REQUIRED_FEATURES),
                "input_range": input_ranges(ds.x[train_rows], ds.feature_names),
                "range_margin": RANGE_MARGIN,
                "calibration": calibrator.to_json(),
                "mean_win_net_bnb": win_mean,
                "mean_nonwin_net_bnb": lose_mean,
                "thresholds": THRESHOLDS,
                "hyperparameters": best,
                "seed": seed,
                "library_versions": library_versions(),
                "training_rows": int(len(train_rows)),
            },
        )
        fold_reports.append(
            {
                "fold": fold,
                "model_id": card["model_id"],
                "class_counts": {
                    "train": class_counts(ds.classes[ds.folds[fold] == 1]),
                    "valid": class_counts(ds.classes[ds.folds[fold] == 2]),
                },
                "trained_on_rows": int(len(train_rows)),
                "calibration_rows": int(len(calib_rows)),
                "calibration": {"kind": calibrator.kind, **selection},
                "mean_win_net_bnb": win_mean,
                "mean_nonwin_net_bnb": lose_mean,
                "evaluation": evaluate(
                    raw_eval,
                    calibrator.apply(raw_eval),
                    y_eval,
                    ds.net_bnb[eval_rows],
                    win_mean,
                    lose_mean,
                ),
                "onnx_vs_lightgbm_max_abs_diff": drift,
            }
        )
        if progress:
            progress_line(2, done, total)
    report = {
        "dataset_id": ds.dataset_id,
        "seed": seed,
        "feature_manifest_sha256": ds.manifest_sha256,
        "unknown_rows_excluded": int(np.sum(ds.classes == "unknown")),
        "chosen_hyperparameters": best,
        "grid": grid_results,
        "library_versions": library_versions(),
        "folds": fold_reports,
    }
    (out_dir / ds.dataset_id[:12]).mkdir(parents=True, exist_ok=True)
    (out_dir / ds.dataset_id[:12] / "report.json").write_text(
        json.dumps(report, indent=2, sort_keys=True) + "\n"
    )
    return report


def make_fixture(out: Path, seed: int = 11) -> None:
    """A tiny synthetic model plus the Python predictions Rust must reproduce."""
    rng = np.random.default_rng(seed)
    names = ["age_blocks", "liquidity_bnb", "f2", "f3", "f4", "f5"]
    x = rng.normal(size=(1500, 6)).astype(np.float32)
    x[:, 0] = np.abs(x[:, 0]) * 100
    x[rng.random(x.shape) < 0.15] = np.nan
    x[:, 5] = np.nan
    signal = np.nan_to_num(x[:, 0]) / 100 + np.nan_to_num(x[:, 2]) ** 2 + rng.normal(size=1500)
    y = (signal > 1.2).astype(int)
    model = lgb.LGBMClassifier(**lgb_params({"num_leaves": 5, "n_estimators": 25}, seed)).fit(
        x[:1000], y[:1000]
    )
    proto = to_onnx(model, 6)
    raw_cal = onnx_scores(proto, x[1000:1250])
    calibrators = {
        "platt": cal.fit_platt(raw_cal, y[1000:1250]),
        "isotonic": cal.fit_isotonic(raw_cal, y[1000:1250]),
    }
    probe = x[1250:1290]
    raw = onnx_scores(proto, probe)
    write_model(
        out,
        proto,
        {
            "schema_version": 1,
            "dataset_id": "fixture",
            "fold": 1,
            "feature_manifest_sha256": "fixture-manifest",
            "features": names,
            "required_features": ["age_blocks", "liquidity_bnb"],
            "input_range": input_ranges(x[:1000], names),
            "range_margin": RANGE_MARGIN,
            "calibration": calibrators["platt"].to_json(),
            "mean_win_net_bnb": 0.003,
            "mean_nonwin_net_bnb": -0.008,
            "thresholds": THRESHOLDS,
            "hyperparameters": {"num_leaves": 5, "n_estimators": 25},
            "seed": seed,
            "library_versions": library_versions(),
            "training_rows": 1000,
        },
    )
    parity = {
        "inputs": [[None if np.isnan(v) else float(v) for v in row] for row in probe],
        "raw_onnxruntime": raw.tolist(),
        "raw_lightgbm": positive_scores(model, probe).tolist(),
        "calibrations": {
            name: {"params": c.to_json(), "outputs": c.apply(raw).tolist()}
            for name, c in calibrators.items()
        },
    }
    (out / "parity.json").write_text(json.dumps(parity, indent=1) + "\n")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)
    t = sub.add_parser("train", help="train, calibrate and export every fold")
    t.add_argument("--dataset", type=Path, required=True)
    t.add_argument("--out", type=Path, default=Path("artifacts"))
    t.add_argument("--seed", type=int, default=7)
    t.add_argument("--progress", action="store_true", help="one JSON line per step on stderr")
    f = sub.add_parser("fixture", help="write the small parity fixture used by the Rust tests")
    f.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.command == "train":
        report = train(load_dataset(args.dataset), args.out, args.seed, args.progress)
        print(json.dumps(report["folds"], indent=2, sort_keys=True))
    else:
        make_fixture(args.out)


if __name__ == "__main__":
    main()
