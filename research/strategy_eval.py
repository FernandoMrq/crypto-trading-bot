"""Offline evidence for the survival filter and the flow/buyer feature hypotheses.

Reads a dataset built by ``cryptobot dataset build``. Validation rows are only scored,
never used to fit or calibrate anything; the locked holdout is never opened here. LightGBM
and calibration reuse ``train_gbt`` and ``calibration`` instead of duplicating model code.

    uv run python strategy_eval.py --dataset <dataset dir> [--out report.json]
"""

from __future__ import annotations

import argparse
import dataclasses
import json
from pathlib import Path

import numpy as np

import calibration as cal
import laya_compare as lc
import train_gbt as tg

NEW_FLOW_FEATURES = ("avg_buy_bnb_since_creation", "repeat_buyer_share", "buyer_hhi")
SNAPSHOT_COLUMNS = ("sellable", "buy_tax_bps", "sell_tax_bps", "lp_burned_share_bps")
MAX_TAX_BPS = 500
MIN_LP_BURNED_SHARE_BPS = 5_000
# A fold is only judged when at least this many trainable validation rows have every
# snapshot condition known, so a handful of covered rows cannot claim a majority edge.
MIN_SNAPSHOT_COVERED_PER_FOLD = 100
DEFAULT_HP = {
    "num_leaves": 8,
    "n_estimators": 60,
    "learning_rate": 0.1,
    "min_child_samples": 10,
}
SEED = 7
THRESHOLD = 0.5


def _classes(ds: tg.Dataset) -> np.ndarray:
    return ds.classes


def _fold_valid(ds: tg.Dataset, fold: int) -> np.ndarray:
    return tg.trainable(ds, fold, 2)


def _column(
    ds: tg.Dataset, rows: np.ndarray, columns: dict[str, int], name: str
) -> np.ndarray:
    if name not in columns:
        return np.full(len(rows), np.nan, dtype=ds.x.dtype)
    return ds.x[rows, columns[name]]


def survival_screen(ds: tg.Dataset) -> dict:
    """H1: snapshot veto screen vs approve-all on each validation fold."""
    columns = {name: i for i, name in enumerate(ds.feature_names)}
    missing = [name for name in SNAPSHOT_COLUMNS if name not in columns]
    if missing:
        return {
            "verdict": "insufficient data",
            "reason": f"missing snapshot features: {missing}",
            "folds": {},
        }
    folds: dict[str, dict] = {}
    covered_total = 0
    trainable_total = 0
    for fold in sorted(ds.folds):
        valid = _fold_valid(ds, fold)
        if len(valid) == 0:
            folds[str(fold)] = {
                "rows": 0,
                "snapshot_covered_rows": 0,
                "status": "insufficient data: no validation rows",
            }
            continue
        trainable_total += len(valid)
        snapshot_values = np.column_stack(
            [_column(ds, valid, columns, name) for name in SNAPSHOT_COLUMNS]
        )
        covered = int(np.all(np.isfinite(snapshot_values), axis=1).sum())
        covered_total += covered
        if covered < MIN_SNAPSHOT_COVERED_PER_FOLD:
            folds[str(fold)] = {
                "rows": int(len(valid)),
                "snapshot_covered_rows": covered,
                "status": (
                    "insufficient data: snapshot coverage "
                    f"{covered} < {MIN_SNAPSHOT_COVERED_PER_FOLD}"
                ),
            }
            continue
        sellable = _column(ds, valid, columns, "sellable")
        buy_tax = _column(ds, valid, columns, "buy_tax_bps")
        sell_tax = _column(ds, valid, columns, "sell_tax_bps")
        lp_burned = _column(ds, valid, columns, "lp_burned_share_bps")
        eligible = (
            (sellable == 1.0)
            & (buy_tax <= MAX_TAX_BPS)
            & (sell_tax <= MAX_TAX_BPS)
            & (lp_burned >= MIN_LP_BURNED_SHARE_BPS)
        )
        labels = ds.classes[valid]
        net = ds.net_bnb[valid]
        all_unsellable = int(np.sum(labels == "unsellable"))
        screen_unsellable = int(np.sum(labels[eligible] == "unsellable"))
        all_mean = float(net.mean())
        screen_mean = float(net[eligible].mean()) if eligible.any() else None
        better = (
            bool(eligible.any())
            and screen_unsellable / int(eligible.sum()) < all_unsellable / len(valid)
            and screen_mean is not None
            and screen_mean >= all_mean
        )
        folds[str(fold)] = {
            "rows": int(len(valid)),
            "snapshot_covered_rows": covered,
            "eligible_rows": int(eligible.sum()),
            "eligible_share": float(eligible.mean()),
            "approve_all_unsellable": all_unsellable,
            "approve_all_unsellable_rate": float(all_unsellable / len(valid)),
            "approve_all_net_bnb_total": float(net.sum()),
            "approve_all_net_bnb_mean": all_mean,
            "screen_unsellable": screen_unsellable,
            "screen_unsellable_rate": (
                float(screen_unsellable / int(eligible.sum())) if eligible.any() else None
            ),
            "screen_net_bnb_total": float(net[eligible].sum()) if eligible.any() else 0.0,
            "screen_net_bnb_mean": screen_mean,
            "screen_better": better,
        }
    comparable = [f for f in folds.values() if "screen_better" in f]
    if not comparable or len(comparable) != len(ds.folds):
        verdict = "insufficient data"
    elif sum(1 for f in comparable if f["screen_better"]) * 2 > len(comparable):
        verdict = "supported"
    else:
        verdict = "not supported"
    return {
        "verdict": verdict,
        "min_snapshot_covered_per_fold": MIN_SNAPSHOT_COVERED_PER_FOLD,
        "snapshot_covered_rows": covered_total,
        "trainable_rows": trainable_total,
        "folds": folds,
    }


def _subset(ds: tg.Dataset, names: list[str]) -> tg.Dataset:
    indices = [ds.feature_names.index(name) for name in names]
    return dataclasses.replace(
        ds,
        feature_names=list(names),
        x=ds.x[:, indices],
    )


def training_rows(ds: tg.Dataset, fold: int) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
    """Chronological fit/calibration split of training rows plus untouched validation rows."""
    train = tg.trainable(ds, fold, 1)
    valid = _fold_valid(ds, fold)
    empty = np.array([], dtype=int)
    if len(train) == 0:
        return empty, empty, valid
    order = train[np.argsort(ds.decision_ms[train], kind="stable")]
    if len(order) < 5:
        # Too small for a separate calibration tail: fit on all train rows, raw scores.
        return order, empty, valid
    cut = max(1, int(len(order) * 0.8))
    return order[:cut], order[cut:], valid


def train_and_evaluate_fold(
    ds: tg.Dataset, fold: int, hp: dict | None = None, seed: int = SEED
) -> dict | None:
    """Train on train role only, calibrate on a train tail, score validation rows only."""
    fit_rows, cal_rows, valid_rows = training_rows(ds, fold)
    if len(fit_rows) == 0 or len(valid_rows) == 0:
        return None
    y_fit = (_classes(ds)[fit_rows] == "win").astype(int)
    if len(np.unique(y_fit)) < 2:
        return None
    model = tg.fit(ds, fit_rows, hp if hp is not None else DEFAULT_HP, seed)
    raw_valid = tg.positive_scores(model, ds.x[valid_rows])
    y_valid = (_classes(ds)[valid_rows] == "win").astype(int)
    raw_brier = cal.brier(raw_valid, y_valid)
    calibrated = raw_valid
    calibration_kind = "none"
    if len(cal_rows) >= 4:
        raw_cal = tg.positive_scores(model, ds.x[cal_rows])
        y_cal = (_classes(ds)[cal_rows] == "win").astype(int)
        if len(np.unique(y_cal)) == 2:
            try:
                calibrator, _ = cal.choose_calibrator(raw_cal, y_cal)
                calibrated = calibrator.apply(raw_valid)
                calibration_kind = calibrator.kind
            except ValueError:
                calibrated = raw_valid
    net_train = ds.net_bnb[fit_rows]
    won = _classes(ds)[fit_rows] == "win"
    win_mean = float(net_train[won].mean()) if won.any() else 0.0
    nonwin_mean = float(net_train[~won].mean()) if (~won).any() else 0.0
    metrics = lc.evaluate_scores(
        list(ds.classes[valid_rows]),
        ds.net_bnb[valid_rows],
        calibrated,
        threshold=THRESHOLD,
        win_mean=win_mean,
        nonwin_mean=nonwin_mean,
    )
    labels = ds.classes[valid_rows]
    net = ds.net_bnb[valid_rows]
    return {
        "fold": fold,
        "rows": int(len(valid_rows)),
        "fit_rows": int(len(fit_rows)),
        "calibration_rows": int(len(cal_rows)),
        "calibration": calibration_kind,
        "brier": metrics["brier"],
        "brier_raw": raw_brier,
        "log_loss": metrics["log_loss"],
        "ece": metrics["ece"],
        "ev_net_bnb_total": metrics["expected_value_bnb_total"],
        "ev_net_bnb_per_row": (
            metrics["expected_value_bnb_total"] / len(valid_rows)
            if len(valid_rows)
            else 0.0
        ),
        "net_bnb_total": float(net.sum()),
        "net_bnb_mean": float(net.mean()),
        "approved": metrics["approved"],
        "approved_net_bnb_total": metrics["realized_net_bnb_total"],
        "approved_net_bnb_per_buy": metrics["realized_net_bnb_per_buy"],
        "approved_unsellable_count": metrics["approved_unsellable_count"],
        "unsellable_count": int(np.sum(labels == "unsellable")),
        "win_count": int(np.sum(labels == "win")),
        "loss_count": int(np.sum(labels == "loss")),
    }


def flow_feature_evaluation(ds: tg.Dataset, hp: dict | None = None, seed: int = SEED) -> dict:
    """H2/H3: baseline features vs baseline + the three new flow/buyer features."""
    missing = [name for name in NEW_FLOW_FEATURES if name not in ds.feature_names]
    if missing:
        return {
            "verdict": "insufficient data",
            "reason": f"missing new features: {missing}",
            "folds": {},
        }
    baseline_names = [name for name in ds.feature_names if name not in NEW_FLOW_FEATURES]
    if not baseline_names:
        return {
            "verdict": "insufficient data",
            "reason": "no baseline features",
            "folds": {},
        }
    baseline_ds = _subset(ds, baseline_names)
    enriched_ds = ds
    folds: dict[str, dict] = {}
    comparable = 0
    better = 0
    baseline_unsellable = 0
    enriched_unsellable = 0
    total_folds = len(ds.folds)
    for fold in sorted(ds.folds):
        base = train_and_evaluate_fold(baseline_ds, fold, hp, seed)
        enrich = train_and_evaluate_fold(enriched_ds, fold, hp, seed)
        if base is None or enrich is None:
            folds[str(fold)] = {"status": "insufficient data"}
            continue
        comparable += 1
        brier_better = enrich["brier"] < base["brier"]
        ev_better = enrich["ev_net_bnb_per_row"] > base["ev_net_bnb_per_row"]
        net_c = enrich["approved_net_bnb_per_buy"]
        net_b = base["approved_net_bnb_per_buy"]
        net_better = net_c is not None and (net_b is None or net_c > net_b)
        fold_better = brier_better and ev_better and net_better
        if fold_better:
            better += 1
        baseline_unsellable += base["approved_unsellable_count"]
        enriched_unsellable += enrich["approved_unsellable_count"]
        folds[str(fold)] = {
            "baseline": base,
            "enriched": enrich,
            "brier_better": brier_better,
            "ev_better": ev_better,
            "net_better": net_better,
            "fold_better": fold_better,
        }
    if total_folds == 0 or comparable != total_folds:
        verdict = "insufficient data"
    elif better * 2 > total_folds and enriched_unsellable <= baseline_unsellable:
        verdict = "supported"
    else:
        verdict = "not supported"
    return {
        "verdict": verdict,
        "total_folds": total_folds,
        "comparable_folds": comparable,
        "better_folds": better,
        "baseline_approved_unsellable": baseline_unsellable,
        "enriched_approved_unsellable": enriched_unsellable,
        "folds": folds,
    }


def evaluate_dataset(dataset_dir: Path) -> dict:
    ds = tg.load_dataset(Path(dataset_dir))
    survival = survival_screen(ds)
    flow = flow_feature_evaluation(ds)
    verdicts = [survival["verdict"], flow["verdict"]]
    if "supported" in verdicts:
        verdict = "supported"
    elif all(v == "not supported" for v in verdicts):
        verdict = "not supported"
    else:
        verdict = "insufficient data"
    return {
        "dataset_id": ds.dataset_id,
        "offline_evidence_only": True,
        "not_a_tradable_verdict": True,
        "verdict": verdict,
        "survival": survival,
        "flow_buyer": flow,
        "holdout_touched": False,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--dataset", type=Path, required=True)
    parser.add_argument("--out", type=Path)
    args = parser.parse_args(argv)
    report = evaluate_dataset(args.dataset)
    text = json.dumps(report, indent=2, sort_keys=True) + "\n"
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(text, encoding="utf-8")
    print(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
