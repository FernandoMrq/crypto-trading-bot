"""Laya comparison harness: metrics, promotion rule and the data gate.

Predictors are injected callables returning a win probability in [0, 1] or ``None`` to
abstain. Nothing in this module calls a model or a network, so tests are fully offline and
the harness can evaluate zero-shot, Laya, numeric and combined variants on the same folds.

    uv run python laya_compare.py gate --dataset <dataset dir>
"""

from __future__ import annotations

import argparse
import json
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import numpy as np

import calibration as cal
import laya_dataset as ld

MIN_TRAINABLE_WITH_TEXT = 5_000
TRAIN_CLASSES = ("win", "loss", "unsellable")
ALL_CLASSES = ("win", "loss", "unsellable", "no_fill", "unknown")
VARIANTS = ("zero_shot_floor", "laya_alone", "numeric_alone", "numeric_plus_laya_feature")
DEFAULT_THRESHOLD = 0.5
DEFAULT_CONFIDENT = 0.8


@dataclass(frozen=True)
class FoldData:
    fold: int
    labels: np.ndarray
    net_bnb: np.ndarray
    states: Sequence[Any] = ()


Predictor = Callable[[FoldData], Sequence[float | None]]


def _check_scores(raw: Sequence[float | None], rows: int) -> np.ndarray:
    if len(raw) != rows:
        raise ValueError(f"predictor returned {len(raw)} scores for {rows} rows")
    scores = np.array([np.nan if v is None else float(v) for v in raw], dtype=np.float64)
    finite = np.isfinite(scores)
    if np.any((scores[finite] < 0.0) | (scores[finite] > 1.0)):
        raise ValueError("predictor scores must be probabilities in [0, 1]")
    return scores


def _rate(mask: np.ndarray, labels: np.ndarray) -> dict[str, float]:
    n = int(mask.sum())
    if n == 0:
        return {c: 0.0 for c in TRAIN_CLASSES}
    return {c: float(np.sum(labels[mask] == c) / n) for c in TRAIN_CLASSES}


def _class_counts(labels: np.ndarray, mask: np.ndarray) -> dict[str, int]:
    return {c: int(np.sum(labels[mask] == c)) for c in TRAIN_CLASSES}


def evaluate_scores(
    labels: Sequence[str],
    net_bnb: Sequence[float],
    scores: Sequence[float | None],
    *,
    threshold: float = DEFAULT_THRESHOLD,
    confident: float = DEFAULT_CONFIDENT,
    win_mean: float | None = None,
    nonwin_mean: float | None = None,
) -> dict:
    """Metrics for one variant on one fold. ``None``/NaN score means abstain."""
    labels_arr = np.asarray(list(labels), dtype=object)
    net = np.asarray(net_bnb, dtype=np.float64)
    n = len(labels_arr)
    if len(net) != n:
        raise ValueError("labels and net_bnb must have the same length")
    scores_arr = _check_scores(scores, n)
    covered = np.isfinite(scores_arr)
    p = np.clip(scores_arr[covered], 0.0, 1.0)
    y = (labels_arr[covered] == "win").astype(int)
    approved = covered & (scores_arr >= threshold)

    if n and covered.any():
        covered_labels = labels_arr[covered]
        brier = cal.brier(p, y)
        log_loss = cal.log_loss(p, y)
        ece = cal.ece(p, y)
        if win_mean is None:
            win_rows = net[covered][covered_labels == "win"]
            win_mean = float(win_rows.mean()) if len(win_rows) else 0.0
        if nonwin_mean is None:
            non_rows = net[covered][covered_labels != "win"]
            nonwin_mean = float(non_rows.mean()) if len(non_rows) else 0.0
    else:
        brier = log_loss = ece = 0.0
        win_mean = 0.0 if win_mean is None else win_mean
        nonwin_mean = 0.0 if nonwin_mean is None else nonwin_mean

    hi = np.isfinite(scores_arr) & (scores_arr >= confident)
    lo = np.isfinite(scores_arr) & (scores_arr <= 1.0 - confident)
    high_nonwin = int(np.sum(hi & (labels_arr != "win")))
    low_win = int(np.sum(lo & (labels_arr == "win")))
    approved_net = net[approved]
    expected = p * win_mean + (1.0 - p) * nonwin_mean if len(p) else np.array([])
    approved_p = scores_arr[approved]
    approved_expected = (
        approved_p * win_mean + (1.0 - approved_p) * nonwin_mean
        if len(approved_p)
        else np.array([], dtype=np.float64)
    )
    return {
        "rows": n,
        "covered": int(covered.sum()),
        "approved": int(approved.sum()),
        "coverage": float(covered.mean()) if n else 0.0,
        "abstention_rate": float(1.0 - covered.mean()) if n else 1.0,
        "brier": brier,
        "log_loss": log_loss,
        "ece": ece,
        "label_rates_scored": _rate(covered, labels_arr),
        "label_rates_approved": _rate(approved, labels_arr),
        "unsellable_rate_scored": float(np.mean(labels_arr[covered] == "unsellable"))
        if covered.any()
        else 0.0,
        "approved_unsellable_count": int(np.sum(labels_arr[approved] == "unsellable")),
        "approved_unsellable_rate": float(np.mean(labels_arr[approved] == "unsellable"))
        if approved.any()
        else 0.0,
        "confident_wrong": high_nonwin + low_win,
        "confident_wrong_counts": {
            "confident_win_but_not_win": high_nonwin,
            "confident_not_win_but_win": low_win,
        },
        "class_counts_scored": _class_counts(labels_arr, covered),
        "class_counts_approved": _class_counts(labels_arr, approved),
        "win_mean_bnb": float(win_mean),
        "nonwin_mean_bnb": float(nonwin_mean),
        "realized_net_bnb_total": float(approved_net.sum()) if len(approved_net) else 0.0,
        "realized_net_bnb_per_buy": float(approved_net.mean()) if len(approved_net) else None,
        "expected_value_bnb_total": float(expected.sum()) if len(expected) else 0.0,
        "expected_value_bnb_per_approved": float(approved_expected.mean())
        if len(approved_expected)
        else None,
    }


def evaluate_folds(
    folds: Mapping[int, FoldData],
    predictors: Mapping[str, Predictor],
    *,
    threshold: float = DEFAULT_THRESHOLD,
    confident: float = DEFAULT_CONFIDENT,
    win_means: Mapping[int, float] | None = None,
    nonwin_means: Mapping[int, float] | None = None,
) -> dict:
    """Evaluate every injected predictor on every fold; returns per-fold and per-variant tables."""
    by_fold: dict[int, dict[str, dict]] = {}
    by_variant: dict[str, dict[int, dict]] = {}
    for fold in sorted(folds):
        data = folds[fold]
        by_fold[fold] = {}
        for name, predictor in predictors.items():
            scores = predictor(data)
            metrics = evaluate_scores(
                data.labels,
                data.net_bnb,
                scores,
                threshold=threshold,
                confident=confident,
                win_mean=None if win_means is None else win_means.get(fold),
                nonwin_mean=None if nonwin_means is None else nonwin_means.get(fold),
            )
            metrics["fold"] = fold
            by_fold[fold][name] = metrics
            by_variant.setdefault(name, {})[fold] = metrics
    return {"folds": by_fold, "variants": by_variant}


def promotion_check(by_fold: Mapping[int, Mapping[str, dict]]) -> dict:
    """Combined must beat numeric on Brier and net in most folds without more unsellable buys."""
    folds = sorted(by_fold)
    if not folds:
        return {
            "decision": "insufficient data",
            "folds": 0,
            "folds_combined_better": 0,
            "combined_unsellable": 0,
            "numeric_unsellable": 0,
        }
    better = 0
    combined_unsellable = 0
    numeric_unsellable = 0
    comparable = True
    for fold in folds:
        numeric = by_fold[fold].get("numeric_alone")
        combined = by_fold[fold].get("numeric_plus_laya_feature")
        if numeric is None or combined is None:
            comparable = False
            continue
        combined_unsellable += int(combined.get("approved_unsellable_count", 0))
        numeric_unsellable += int(numeric.get("approved_unsellable_count", 0))
        brier_better = combined.get("brier") is not None and (
            combined["brier"] < numeric.get("brier", float("inf"))
        )
        net_c = combined.get("realized_net_bnb_per_buy")
        net_n = numeric.get("realized_net_bnb_per_buy")
        net_better = net_c is not None and (net_n is None or net_c > net_n)
        if brier_better and net_better:
            better += 1
    if not comparable:
        decision = "insufficient data"
    elif better * 2 > len(folds) and combined_unsellable <= numeric_unsellable:
        decision = "promoted"
    else:
        decision = "not promoted"
    return {
        "decision": decision,
        "folds": len(folds),
        "folds_combined_better": better,
        "combined_unsellable": combined_unsellable,
        "numeric_unsellable": numeric_unsellable,
    }


def gate_dataset(dataset_dir: Path, min_items: int = MIN_TRAINABLE_WITH_TEXT) -> dict:
    """Gate before any Laya dry-run or fine-tune: count trainable items that have text."""
    rows, _folds = ld.load_dataset(Path(dataset_dir))
    trainable = [r for r in rows if r.label in TRAIN_CLASSES]
    with_text = [
        r
        for r in trainable
        if ld.sanitize_text(r.token_name) != ld.MISSING_TEXT
        or ld.sanitize_text(r.token_symbol) != ld.MISSING_TEXT
    ]
    by_class = {c: sum(1 for r in with_text if r.label == c) for c in TRAIN_CLASSES}
    decision = "insufficient data" if len(with_text) < min_items else "ready for dry-run"
    return {
        "decision": decision,
        "trainable_items": len(trainable),
        "trainable_with_text": len(with_text),
        "needed": min_items,
        "trainable_with_text_by_class": by_class,
        "total_rows": len(rows),
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)
    gate = sub.add_parser("gate", help="check the 5,000-item text gate before any Laya run")
    gate.add_argument("--dataset", type=Path, required=True)
    gate.add_argument("--min-items", type=int, default=MIN_TRAINABLE_WITH_TEXT)
    args = parser.parse_args(argv)
    report = gate_dataset(args.dataset, args.min_items)
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
