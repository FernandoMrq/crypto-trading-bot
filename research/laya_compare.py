"""Offline H4 v2 gate and paper replay candidate comparison.

    uv run python laya_compare.py gate --dataset D
    uv run python laya_compare.py compare --dataset D --scores S --out report.json [--sidecars J]

J defaults to S.parent/jsonl. For calibration and valid, join J/fold_{fold}_{role}.sidecar.json
to S/{zero_shot,tuned}/fold_{fold}_{role}.scores.jsonl by dataset_id, fold, role, row_id
and state_sha256. Only p_win is allowed in addition to those keys.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
from collections import Counter, defaultdict
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq

import calibration as cal
import laya_dataset as ld
import train_gbt as tg

PROTOCOL = "H4 v2"
MIN_ROWS = {"fit": 5000, "calibration": 500, "valid": 1000}
FOLDS = (1, 2, 3)
TRAIN_CLASSES = ld.TRAIN_CLASSES
NUMERIC = "numeric_alone"
VETO = "numeric_with_laya_veto"
VARIANTS = (NUMERIC, "zero_shot_floor", "laya_alone", VETO)
LAYA_PIN = {
    "model_repo": "convaiinnovations/laya",
    "laya_version": "0.6.0",
    "model_revision": "55cf4c4ebb4ebe31b2550e8bdf3bd21b99753851",
}
DEFAULT_THRESHOLD = tg.THRESHOLDS["min_probability"]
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
    approved = covered & (scores_arr >= threshold)
    p = scores_arr[covered]

    if covered.any():
        covered_labels = labels_arr[covered]
        if win_mean is None:
            win_rows = net[covered][covered_labels == "win"]
            win_mean = float(win_rows.mean()) if len(win_rows) else 0.0
        if nonwin_mean is None:
            non_rows = net[covered][covered_labels != "win"]
            nonwin_mean = float(non_rows.mean()) if len(non_rows) else 0.0
    else:
        win_mean = 0.0 if win_mean is None else win_mean
        nonwin_mean = 0.0 if nonwin_mean is None else nonwin_mean

    metrics = _metrics(labels_arr, net, scores_arr, approved, confident)
    expected = p * win_mean + (1.0 - p) * nonwin_mean if len(p) else np.array([])
    approved_p = scores_arr[approved]
    approved_expected = (
        approved_p * win_mean + (1.0 - approved_p) * nonwin_mean
        if len(approved_p)
        else np.array([], dtype=np.float64)
    )
    return {
        **metrics,
        "win_mean_bnb": float(win_mean),
        "nonwin_mean_bnb": float(nonwin_mean),
        "expected_value_bnb_total": float(expected.sum()) if len(expected) else 0.0,
        "expected_value_bnb_per_approved": float(approved_expected.mean())
        if len(approved_expected)
        else None,
    }


def _metrics(labels_arr, net, scores_arr, approved, confident=DEFAULT_CONFIDENT):
    n = len(labels_arr)
    covered = np.isfinite(scores_arr)
    p = scores_arr[covered]
    y = (labels_arr[covered] == "win").astype(int)
    brier = cal.brier(p, y) if len(p) else 0.0
    log_loss = cal.log_loss(p, y) if len(p) else 0.0
    ece = cal.ece(p, y) if len(p) else 0.0
    hi = covered & (scores_arr >= confident)
    lo = covered & (1.0 - scores_arr >= confident)
    high_nonwin = int(np.sum(hi & (labels_arr != "win")))
    low_win = int(np.sum(lo & (labels_arr == "win")))
    approved_net = net[approved]
    return {
        "base_rate": float(y.mean()) if len(y) else None,
        "class_errors": _class_counts(
            labels_arr, covered & ((scores_arr >= DEFAULT_THRESHOLD) != (labels_arr == "win"))
        ),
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
        "realized_net_bnb_total": float(approved_net.sum()) if len(approved_net) else 0.0,
        "realized_net_bnb_per_buy": float(approved_net.mean()) if len(approved_net) else None,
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


def _has_text(row):
    return (
        ld.sanitize_text(row.token_name) != ld.MISSING_TEXT
        or ld.sanitize_text(row.token_symbol) != ld.MISSING_TEXT
    )


def _gate(rows, splits):
    eligible = {row.row_id for row in rows if row.label in TRAIN_CLASSES and _has_text(row)}
    failures = []
    folds = {}
    totals = {role: set() for role in MIN_ROWS}
    if set(splits) != set(FOLDS):
        failures.append(f"expected folds {FOLDS}, got {sorted(splits)}")
    for fold in FOLDS:
        folds[fold] = {}
        seen = set()
        for role, minimum in MIN_ROWS.items():
            ids = splits.get(fold, {}).get(role, [])
            unique = set(ids)
            prefix = f"fold {fold} {role}"
            if len(unique) != len(ids) or seen & unique:
                failures.append(f"{prefix}: repeated row IDs")
            if unique - eligible:
                failures.append(f"{prefix}: {len(unique - eligible)} ineligible rows")
            seen.update(unique)
            unique &= eligible
            totals[role].update(unique)
            counts = Counter(rows[i].label for i in unique)
            folds[fold][role] = {
                "total": len(unique),
                "classes": {c: counts[c] for c in TRAIN_CLASSES},
            }
            if len(unique) < minimum:
                failures.append(f"{prefix}: {len(unique)} < {minimum}")
            for label in TRAIN_CLASSES:
                if not counts[label]:
                    failures.append(f"{prefix}: missing {label}")
    labels = Counter(row.label for row in rows)
    trainable = sum(labels[c] for c in TRAIN_CLASSES)
    text_labels = Counter(rows[i].label for i in eligible)
    return {
        "protocol": PROTOCOL,
        "decision": "insufficient data" if failures else "ready for dry-run",
        "failures": failures,
        "folds": folds,
        "needed": MIN_ROWS,
        "descriptive_unique_rows_by_role": {role: len(ids) for role, ids in totals.items()},
        "total_rows": len(rows),
        "trainable_items": trainable,
        "trainable_with_text": len(eligible),
        "trainable_with_text_by_class": {c: text_labels[c] for c in TRAIN_CLASSES},
        "excluded": {
            "missing_text": trainable - len(eligible),
            **{c: labels[c] for c in ld.EXCLUDED_CLASSES},
        },
    }


def gate_dataset(dataset_dir: Path) -> dict:
    """Count only eligible IDs in each purged role of each original fold."""
    splits = ld.h4_splits(dataset_dir)
    rows, _ = ld.load_dataset(dataset_dir)
    return _gate(rows, splits)


class InvalidForecast(ValueError):
    """A calibrated comparison cannot proceed."""


def _check_vector(p, name, *, variable=True):
    if not np.all((0 <= p) & (p <= 1)):
        raise InvalidForecast(f"{name}: invalid probability")
    if variable and (not len(p) or np.ptp(p) == 0):
        raise InvalidForecast(f"{name}: constant scores")


def _platt(raw_cal, labels, raw_valid, name):
    _check_vector(raw_cal, f"{name} calibration")
    _check_vector(raw_valid, f"{name} validation", variable=False)
    model = cal.fit_platt(raw_cal, (labels == "win").astype(int))
    if not (model.a > 0 and math.isfinite(model.a) and math.isfinite(model.b)):
        raise InvalidForecast(f"{name}: invalid or nonpositive Platt slope")
    _check_vector(model.apply(raw_cal), f"{name} calibrated tail")
    return model.apply(raw_valid), model.to_json()


def _opinion(features: pa.Table, ranges: dict) -> np.ndarray:
    """Use original f64 values and distinguish optional nulls from present NaNs."""
    ok = np.ones(len(features), dtype=bool)
    for name in tg.REQUIRED_FEATURES:
        if name not in ranges:
            raise ValueError(f"missing required feature column {name}")
    for name, bounds in ranges.items():
        column = features[name]
        missing = column.is_null().to_numpy()
        values = column.to_numpy()
        with np.errstate(over="ignore"):
            valid = np.isfinite(values) & np.isfinite(values.astype(np.float32))
        if bounds is not None:
            lo, hi = bounds
            margin = tg.RANGE_MARGIN * (hi - lo if hi > lo else max(abs(lo), 1.0))
            valid &= (values >= lo - margin) & (values <= hi + margin)
        ok &= valid if name in tg.REQUIRED_FEATURES else valid | missing
    return ok


def _numeric_buys(p, opinion, win_mean, nonwin_mean):
    ev = p * win_mean + (1 - p) * nonwin_mean
    return opinion & (p >= DEFAULT_THRESHOLD) & (ev > tg.THRESHOLDS["min_expected_value_bnb"])


def _numeric_fold(ds, features, split, fold):
    # strategy_eval imports evaluate_scores from this module.
    import strategy_eval as se

    fit = np.asarray(split["fit"])
    tail = np.asarray(split["calibration"])
    eligible = np.asarray(split["valid"])
    full = tg.trainable(ds, fold, 2)
    missing = np.setdiff1d(full, eligible)
    ids = np.concatenate((eligible, missing))
    if len(ids) != len(full):
        raise ValueError(f"fold {fold}: validation IDs outside original trainable validation")
    if np.isinf(ds.x[fit]).any():
        raise InvalidForecast(f"fold {fold}: nonfinite fit input")
    model = tg.fit(ds, fit, se.DEFAULT_HP, se.SEED)
    ranges = tg.input_ranges(ds.x[fit], ds.feature_names)
    won = ds.classes[fit] == "win"
    win_mean = float(ds.net_bnb[fit][won].mean())
    nonwin_mean = float(ds.net_bnb[fit][~won].mean())
    p, coefficients = _platt(
        tg.positive_scores(model, ds.x[tail]),
        ds.classes[tail],
        tg.positive_scores(model, ds.x[ids]),
        f"fold {fold} numeric",
    )
    _check_vector(p[: len(eligible)], f"fold {fold} numeric validation")
    opinion = _opinion(features.take(ids), ranges)
    return {
        "ids": ids,
        "p": p,
        "opinion": opinion,
        "buy": _numeric_buys(p, opinion, win_mean, nonwin_mean),
        "text": np.arange(len(ids)) < len(eligible),
    }, {
        "numeric": coefficients,
        "win_mean_bnb": win_mean,
        "nonwin_mean_bnb": nonwin_mean,
        "input_ranges": ranges,
    }


def _identity(record, expected, path):
    if not isinstance(record, dict) or any(
        type(record.get(k)) is not type(v) or record[k] != v for k, v in expected.items()
    ):
        raise ValueError(f"{path}: identity mismatch, expected {expected}")


def _load_scores(path, identity, expected):
    scores = {}
    with path.open(encoding="utf-8") as stream:
        for number, line in enumerate(stream, 1):
            record = json.loads(line)
            _identity(record, identity, f"{path}:{number}")
            if record.keys() != identity.keys() | {"row_id", "state_sha256", "p_win"}:
                raise ValueError(f"{path}:{number}: unexpected score schema")
            i = record["row_id"]
            if type(i) is not int or i not in expected or i in scores:
                raise ValueError(f"{path}:{number}: extra or duplicate row_id {i}")
            if record["state_sha256"] != expected[i]:
                raise ValueError(f"{path}:{number}: state_sha256 mismatch for row {i}")
            p = record["p_win"]
            if type(p) not in (float, int) or not 0 <= p <= 1:
                raise InvalidForecast(f"{path}:{number}: invalid p_win for row {i}")
            scores[i] = p
    if len(scores) != len(expected):
        raise ValueError(f"{path}: missing {len(expected) - len(scores)} score rows")
    return np.array([scores[i] for i in expected], dtype=float)


def _laya_fold(ds, rows, split, fold, sidecars, scores, report):
    hashes = report["file_sha256"]
    vectors = {"zero_shot": {}, "tuned": {}}
    for role in ("calibration", "valid"):
        stem = f"fold_{fold}_{role}"
        path = sidecars / f"{stem}.sidecar.json"
        identity = {"dataset_id": ds.dataset_id, "fold": fold, "role": role}
        sidecar = json.loads(path.read_bytes())
        _identity(sidecar, identity, path)
        entries = sidecar.get("rows")
        ids = split[role]
        if not isinstance(entries, list) or len(entries) != len(ids):
            raise ValueError(f"{path}: wrong sidecar row count")
        expected = {}
        for i, entry in zip(ids, entries, strict=True):
            state_hash = hashlib.sha256(ld.render_state(rows[i]).encode()).hexdigest()
            _identity(entry, {**identity, "row_id": i, "state_sha256": state_hash}, path)
            expected[i] = state_hash
        sidecar_hash = hashes[path.name] = _sha256(path)
        for model in vectors:
            path = scores / model / f"{stem}.scores.jsonl"
            vectors[model][role] = _load_scores(path, identity, expected)
            score_hash = hashes[f"{model}/{path.name}"] = _sha256(path)
            meta_path = path.with_suffix(".meta.json")
            if meta_path.exists():
                meta = json.loads(meta_path.read_bytes())
                _identity(
                    meta,
                    {
                        **identity,
                        **LAYA_PIN,
                        "model_tag": model,
                        "rows": len(ids),
                        "scores_sha256": score_hash,
                        "sidecar_sha256": sidecar_hash,
                    },
                    meta_path,
                )
                key = f"tuned/fold_{fold}" if model == "tuned" else model
                checkpoint = meta.get("checkpoint_sha256")
                if (
                    not checkpoint
                    or report["checkpoints"].setdefault(key, checkpoint) != checkpoint
                ):
                    raise ValueError(f"{meta_path}: missing or inconsistent checkpoint")
                hashes[f"{model}/{meta_path.name}"] = _sha256(meta_path)
    tuned = vectors["tuned"]
    p, coefficients = _platt(
        tuned["calibration"],
        ds.classes[split["calibration"]],
        tuned["valid"],
        f"fold {fold} tuned",
    )
    _check_vector(p, f"fold {fold} tuned validation")
    return vectors["zero_shot"]["valid"], p, coefficients


def _sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def veto_mask(numeric_buys: np.ndarray, tuned: Sequence[float | None]) -> np.ndarray:
    """NoOpinion passes through. Only the missing-text sensitivity uses it offline."""
    return numeric_buys & ~(np.asarray(tuned, dtype=float) < DEFAULT_THRESHOLD)


def paired_bootstrap(pairs: Sequence[str], delta: Sequence[float]) -> dict:
    """Resample whole pairs across all folds, including pairs with zero policy delta."""
    grouped = defaultdict(float)
    for pair, value in zip(pairs, delta, strict=True):
        grouped[pair] += float(value)
    values = np.array([grouped[pair] for pair in sorted(grouped)])
    rng = np.random.default_rng(0)
    totals = [rng.choice(values, len(values)).sum() for _ in range(2000)]
    return {
        "method": "paired percentile cluster bootstrap by pair, total veto minus numeric BNB",
        "pairs": len(grouped),
        "seed": 0,
        "resamples": len(totals),
        "estimate": float(values.sum()),
        "ci95": np.quantile(totals, [0.025, 0.975]).tolist(),
    }


def promotion_check(by_fold: Mapping[int, Mapping[str, dict]], bootstrap: dict) -> dict:
    """Only the veto can qualify, and only for paper replay."""
    reasons = []
    improved = []
    pooled_net = 0.0
    insufficient = set(by_fold) != set(FOLDS)
    if insufficient:
        reasons.append("expected exactly folds 1, 2, 3")
    for fold, variants in by_fold.items():
        if any(variants.get(name, {}).get("coverage") != 1 for name in VARIANTS):
            insufficient = True
            reasons.append(f"fold {fold}: incomplete variants or forecasts")
            continue
        numeric, veto = variants[NUMERIC], variants[VETO]
        if numeric["buy_pairs"] < 30:
            insufficient = True
            reasons.append(f"fold {fold}: numeric_buy_pairs_lt_30")
        if 2 * veto["approved"] < numeric["approved"]:
            reasons.append(f"fold {fold}: retained fewer than 50% of numeric buys")
        if veto["buy_pairs"] < 30:
            reasons.append(f"fold {fold}: fewer than 30 veto buy pairs")
        for key in ("approved_unsellable_count", "approved_unsellable_rate"):
            if veto[key] > numeric[key]:
                reasons.append(f"fold {fold}: worse {key}")
        pooled_net += veto["realized_net_bnb_total"]
        if (
            veto["approved"]
            and numeric["approved"]
            and veto["realized_net_bnb_per_buy"] > numeric["realized_net_bnb_per_buy"]
            and veto["realized_net_bnb_total"] > numeric["realized_net_bnb_total"]
        ):
            improved.append(fold)
    if len(improved) < 2:
        reasons.append("both net measures must improve together in at least two folds")
    if not pooled_net > 0:
        reasons.append("pooled veto net must be positive")
    if not bootstrap or not bootstrap["ci95"][0] > 0:
        reasons.append("bootstrap lower bound must be positive")
    decision = "not promoted" if reasons else "promoted"
    return {
        "decision": "insufficient data" if insufficient else decision,
        "paper_replay_candidate": not reasons,
        "reasons": reasons,
        "improved_folds": improved,
    }


def _pooled(batches):
    return {
        key: np.concatenate([batch[key] for batch in batches.values()])
        for key in next(iter(batches.values()))
    }


def _summarize(ds, pairs, batch, *, full=False):
    keep = slice(None) if full else batch["text"]
    ids = batch["ids"][keep]
    p = batch["p"][keep]
    buy = batch["buy"][keep]
    abstentions = int((~batch["opinion"][keep]).sum())
    variants = {}

    def add(name, forecast, actions):
        variants[name] = {
            **_metrics(ds.classes[ids], ds.net_bnb[ids], forecast, actions),
            "buy_pairs": len(set(pairs[ids[actions]])),
            "policy_abstentions": abstentions,
        }

    add(NUMERIC, p, buy)
    if "veto" in batch:
        add(VETO, p, batch["veto"][keep])
        if not full:
            for name in ("zero_shot_floor", "laya_alone"):
                forecast = batch[name]
                add(name, forecast, buy & (forecast >= DEFAULT_THRESHOLD))
    if full:
        variants["missing_text_rows"] = int((~batch["text"]).sum())
        variants["bypassed_numeric_buys"] = int((~batch["text"] & buy).sum())
    return variants


def _report_metrics(report, ds, pairs, batches):
    pooled = _pooled(batches)
    report["folds"] = {f: _summarize(ds, pairs, b) for f, b in batches.items()}
    report["pooled"] = _summarize(ds, pairs, pooled)
    report["sensitivity"] = {
        "promotion_input": False,
        "policy": "Same numeric fit and calibration on all trainable validation rows. "
        "Bypass veto when both text fields are missing. Rust currently calls Laya then.",
        "folds": {f: _summarize(ds, pairs, b, full=True) for f, b in batches.items()},
        "pooled": _summarize(ds, pairs, pooled, full=True),
    }
    report["action_masks"] = {
        f: {
            name: batch[name].tolist()
            for name in ("ids", "text", "opinion", "buy", "veto")
            if name in batch
        }
        for f, batch in batches.items()
    }
    return pooled


def compare_dataset(dataset_dir: Path, scores: Path, sidecars: Path | None = None) -> dict:
    """Run numeric first. Insufficient gates and collapsed forecasts never qualify."""
    import strategy_eval as se

    splits = ld.h4_splits(dataset_dir)
    rows, _ = ld.load_dataset(dataset_dir)
    gate = _gate(rows, splits)
    summary = json.loads((dataset_dir / "summary.json").read_bytes())
    hashes = {
        name: _sha256(dataset_dir / name)
        for name in (
            "summary.json",
            "features.parquet",
            "labels.parquet",
            "folds.parquet",
            "text.parquet",
        )
    }
    report = {
        "protocol": PROTOCOL,
        "dataset_id": summary["dataset_id"],
        "dataset_hashes": {k: v for k, v in summary.items() if k.endswith(("_sha256", "_hash"))},
        "file_sha256": hashes,
        "checkpoints": {},
        "config": {
            "numeric": tg.lgb_params(se.DEFAULT_HP, se.SEED),
            "versions": tg.library_versions(),
            "required_features": tg.REQUIRED_FEATURES,
            "range_margin": tg.RANGE_MARGIN,
            "thresholds": tg.THRESHOLDS,
            "laya_pin": LAYA_PIN,
            "policy": "Numeric buys require opinion, p >= 0.5 and EV > 0. Laya-only forecasts "
            "are raw floor or Platt tuned. Their diagnostic approvals require a numeric "
            "buy and p >= 0.5. Veto keeps numeric forecast and removes only buys "
            "with tuned p < 0.5. NoOpinion passes through. In action_masks, buy and veto "
            "mark approved buys before and after veto respectively, aligned to ids. "
            "Only text=true rows enter the comparison.",
        },
        "decision": "insufficient data",
        "paper_replay_candidate": False,
        "gate": gate,
        "reasons": gate["failures"],
        "fallback_trigger": None,
        "calibration": {},
        "numeric_buy_pairs_lt_30": [],
    }
    if gate["failures"]:
        return report

    ds = tg.load_dataset(dataset_dir)
    features = pq.read_table(dataset_dir / "features.parquet", columns=ds.feature_names)
    pairs = np.array([r.pair for r in rows], dtype=object)
    if not np.isfinite(ds.net_bnb[np.isin(ds.classes, TRAIN_CLASSES)]).all():
        raise ValueError("nonfinite net_bnb in trainable labels")
    if any(not isinstance(pair, str) or not pair for pair in pairs):
        raise ValueError("missing pair identifier")
    batches = {}
    try:
        for fold in FOLDS:
            batches[fold], report["calibration"][fold] = _numeric_fold(
                ds, features, splits[fold], fold
            )
            batch = batches[fold]
            if any(_has_text(rows[i]) for i in batch["ids"][~batch["text"]]):
                raise ValueError(f"fold {fold}: eligible row missing from validation")
        _report_metrics(report, ds, pairs, batches)
        small = [f for f, m in report["folds"].items() if m[NUMERIC]["buy_pairs"] < 30]
        if small:
            report["numeric_buy_pairs_lt_30"] = small
            report["fallback_trigger"] = "numeric_buy_pairs_lt_30"
            report["reasons"] = [f"fold {fold}: numeric_buy_pairs_lt_30" for fold in small]
            return report

        for fold, batch in batches.items():
            floor, tuned, coefficients = _laya_fold(
                ds,
                rows,
                splits[fold],
                fold,
                sidecars or scores.parent / "jsonl",
                scores,
                report,
            )
            report["calibration"][fold]["tuned"] = coefficients
            batch["zero_shot_floor"] = floor
            batch["laya_alone"] = tuned
            full_tuned = np.full(len(batch["ids"]), np.nan)
            full_tuned[batch["text"]] = tuned
            batch["veto"] = veto_mask(batch["buy"], full_tuned)
    except InvalidForecast as exc:
        report.update(reasons=[str(exc)], fallback_trigger="invalid_or_collapsed_scores")
        return report
    except (FileNotFoundError, ValueError) as exc:
        report["reasons"] = [str(exc)]
        return report

    pooled = _report_metrics(report, ds, pairs, batches)
    text = pooled["text"]
    ids = pooled["ids"][text]
    delta = np.where(pooled["buy"][text] & ~pooled["veto"][text], -ds.net_bnb[ids], 0.0)
    report["bootstrap"] = paired_bootstrap(pairs[ids], delta)
    report.update(promotion_check(report["folds"], report["bootstrap"]))
    if not report["paper_replay_candidate"]:
        report["fallback_trigger"] = "failed_veto_verdict"
    return report


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)
    gate = sub.add_parser("gate", help="check H4 v2 per-fold thresholds")
    gate.add_argument("--dataset", type=Path, required=True)
    compare = sub.add_parser("compare", help="write the H4 v2 paper replay candidate report")
    compare.add_argument("--dataset", type=Path, required=True)
    compare.add_argument("--scores", type=Path, required=True)
    compare.add_argument("--sidecars", type=Path, help="default: sibling jsonl directory of scores")
    compare.add_argument("--out", type=Path, required=True, help="output JSON file")
    args = parser.parse_args(argv)
    if args.command == "gate":
        print(json.dumps(gate_dataset(args.dataset), indent=2, sort_keys=True))
    else:
        report = compare_dataset(args.dataset, args.scores, args.sidecars)
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(report, indent=2, sort_keys=True, allow_nan=False) + "\n")
        print(json.dumps({"decision": report["decision"], "reasons": report["reasons"]}, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
