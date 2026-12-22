"""Scenario evaluation of the walk-forward `model_signal` models on out-of-sample rows.

Protocol: `.docs/research/newcoins-scenarios.md`. Nothing here is fitted except a copy of each
fold's model to read its feature importance.

    uv run python newcoins_scenarios.py --dataset <dir> --models artifacts/<id12> \
        --tables <data>/tables --klines <store>/tables/klines --out <dir> \
        [--cost name=<dataset dir> ...] [--runs <replay runs dir> ...]
"""

from __future__ import annotations

import argparse
import csv
import datetime as dt
import json
from collections import Counter
from pathlib import Path

import numpy as np
import onnx
import pyarrow as pa
import pyarrow.compute as pc
import pyarrow.parquet as pq
from sklearn.metrics import roc_auc_score

import calibration as cal
import train_gbt as tg

WBNB = "0xbb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c"
MINUTE = 60_000
DAY = 1_440 * MINUTE
BUY_BNB = 0.01
RESAMPLES = 2_000
SEED = 7
MIN_TRADES, MIN_DAYS = 30, 5
GATE_SELLS, GATE_LIQUIDITY = 3, 0.1
SERIAL = 20
PANCAKE_ROUTER = "0x10ed43c718714eb63d5aa57b78b54704e256024e"
TREND = 0.01
# Before the first sample day: the volatility threshold never sees the sample.
VOL_REFERENCE = ("2026-08-25", "2026-11-23")
LIQUIDITY_EDGES = [0.1, 2.0, 10.0, 50.0]
LIQUIDITY_NAMES = ["<0.1", "0.1-2", "2-10", "10-50", ">=50"]
AGES = ["2m", "5m", "15m", "60m"]
EXTRA_SLIPPAGE = 0.05
FEATURE_GROUPS = {
    "age": ("age_blocks",),
    "market klines": ("bnbusdt_", "btcusdt_"),
    "liquidity and reserve change": ("liquidity_bnb", "reserve_change_"),
    "flow windows": ("buys_", "sells_", "buy_volume_", "sell_volume_"),
    "buyers": ("unique_buyers", "largest_buyer", "avg_buy", "repeat_buyer", "buyer_hhi"),
    "snapshot (tax, sellable, LP)": (
        "buy_tax",
        "sell_tax",
        "sellable",
        "lp_burned",
        "snapshot_method",
    ),
    "creator": ("creator_",),
}


def day_of(ms: int) -> str:
    return dt.datetime.fromtimestamp(ms / 1000, dt.UTC).date().isoformat()


def ms_of(day: str) -> int:
    return int(dt.datetime.fromisoformat(day).replace(tzinfo=dt.UTC).timestamp() * 1000)


def summarize(net: np.ndarray, days: np.ndarray, seed: int = SEED) -> dict:
    """Trade statistics with a day-cluster bootstrap of the mean and the win rate.

    Within a single day the clusters are the trades: each one is a different pair.
    """
    n = len(net)
    unique, idx = np.unique(days, return_inverse=True)
    out = {"n": n, "days": len(unique), "insufficient": n < MIN_TRADES or len(unique) < MIN_DAYS}
    if n == 0:
        return {**out, "total": 0.0, "mean": None, "mean_ci": None, "win": None, "win_ci": None}
    clusters = len(unique)
    if clusters == 1:
        idx, clusters = np.arange(n), n
    sums = np.stack(
        [
            np.bincount(idx, weights=net),
            np.bincount(idx, weights=(net > 0).astype(float)),
            np.bincount(idx).astype(float),
        ]
    )
    picks = np.random.default_rng(seed).integers(0, clusters, (RESAMPLES, clusters))
    total, wins, count = (sums[i][picks].sum(axis=1) for i in range(3))
    interval = lambda v: [float(q) for q in np.quantile(v, [0.025, 0.975])]  # noqa: E731
    spread = clusters > 1
    return {
        **out,
        "total": float(net.sum()),
        "mean": float(net.mean()),
        "mean_ci": interval(total / count) if spread else None,
        "win": float((net > 0).mean()),
        "win_ci": interval(wins / count) if spread else None,
    }


def scorable(x: np.ndarray, names: list[str], card: dict) -> np.ndarray:
    """Rows the Rust `Scorer` gives an opinion on (required present, inside the training range)."""
    ok = np.ones(len(x), dtype=bool)
    for name in card["required_features"]:
        ok &= ~np.isnan(x[:, names.index(name)])
    for i, name in enumerate(names):
        bounds = card["input_range"].get(name)
        if bounds is None:
            continue
        lo, hi = bounds
        width = hi - lo
        margin = card["range_margin"] * (width if width > 0 else max(abs(lo), 1.0))
        v = x[:, i].astype(np.float64)
        ok &= ~((v < lo - margin) | (v > hi + margin))
    return ok


def first_per_pair(mask: np.ndarray, pairs: np.ndarray) -> np.ndarray:
    """Rows (time ordered) of the first `mask` row of each pair."""
    rows = np.flatnonzero(mask)
    _, first = np.unique(pairs[rows], return_index=True)
    return np.sort(rows[first])


def attempted_rows(classes: np.ndarray, net: np.ndarray) -> np.ndarray:
    """A buy was sent: filled (win, loss, unsellable) or reverted paying gas."""
    return np.isin(classes, tg.TRAIN_CLASSES) | ((classes == "no_fill") & (net != 0))


def sells_before(
    tables: Path, pairs: np.ndarray, decision_ms: np.ndarray, quote: str = WBNB
) -> np.ndarray:
    """Sells of the pair's token observed up to each row's decision time."""
    wanted = pa.array(np.unique(pairs))
    token0 = {}
    for f in sorted((tables / "pairs").glob("*/*.parquet")):
        t = pq.ParquetFile(f).read(columns=["pair", "token0"])
        t = t.filter(pc.is_in(t["pair"], wanted))
        token0.update(zip(t["pair"].to_pylist(), t["token0"].to_pylist(), strict=True))
    token_is_0 = pa.array([p for p, t in token0.items() if t != quote])
    zero = pa.scalar(bytes(16), pa.binary(16))
    times: dict[str, list[np.ndarray]] = {}
    columns = ["pair", "kind", "amount0_in", "amount1_in", "amount0_out", "amount1_out"]
    for f in sorted((tables / "pair_events").glob("*/*.parquet")):
        t = pq.ParquetFile(f).read(columns=[*columns, "available_at_ms"])
        t = t.filter(pc.and_(pc.equal(t["kind"], "swap"), pc.is_in(t["pair"], wanted)))
        positive = {c: pc.not_equal(t[c], zero) for c in columns[2:]}
        is0 = pc.is_in(t["pair"], token_is_0)
        sold = pc.if_else(
            is0,
            pc.and_(positive["amount0_in"], positive["amount1_out"]),
            pc.and_(positive["amount1_in"], positive["amount0_out"]),
        )
        t = t.filter(sold).select(["pair", "available_at_ms"])
        if t.num_rows == 0:
            continue
        names, at = np.asarray(t["pair"].to_pylist()), t["available_at_ms"].to_numpy()
        order = np.argsort(names, kind="stable")
        unique, start = np.unique(names[order], return_index=True)
        for name, chunk in zip(unique, np.split(at[order], start[1:]), strict=True):
            times.setdefault(str(name), []).append(chunk)
    sorted_times = {p: np.sort(np.concatenate(c)) for p, c in times.items()}
    empty = np.array([], dtype=np.int64)
    return np.array(
        [
            np.searchsorted(sorted_times.get(p, empty), t, side="right")
            for p, t in zip(pairs, decision_ms, strict=True)
        ]
    )


def trailing_day(
    open_ms: np.ndarray, available_ms: np.ndarray, close: np.ndarray, at_ms: np.ndarray
) -> tuple[np.ndarray, np.ndarray]:
    """24 h return and 1m volatility from bars known at `at_ms`; NaN if stale or gappy."""
    log = np.log(close)
    step = np.diff(log, prepend=log[0])
    s1, s2 = np.cumsum(step), np.cumsum(step**2)
    i = np.searchsorted(available_ms, at_ms, side="right") - 1
    j = i - 1_440
    ok = (j >= 0) & (i >= 0)
    i, j = np.maximum(i, 0), np.maximum(j, 0)
    ok &= (open_ms[i] - open_ms[j] == DAY) & (at_ms - available_ms[i] <= 5 * MINUTE)
    mean = (s1[i] - s1[j]) / 1_440
    var = np.maximum((s2[i] - s2[j]) / 1_440 - mean**2, 0.0)
    return (
        np.where(ok, close[i] / close[j] - 1.0, np.nan),
        np.where(ok, np.sqrt(var), np.nan),
    )


def regimes(klines: Path, at_ms: np.ndarray) -> tuple[dict, dict]:
    """Per symbol, a trend and a volatility label for every instant, plus the thresholds."""
    first = ms_of(VOL_REFERENCE[0]) - 2 * DAY
    columns = ["symbol", "interval", "open_time_ms", "close", "available_at_ms"]
    parts = []
    for day in sorted(klines.iterdir()):
        if not first <= ms_of(day.name) <= at_ms.max():
            continue
        for f in sorted(day.glob("*.parquet")):
            t = pq.ParquetFile(f).read(columns=columns)
            parts.append(t.filter(pc.equal(t["interval"], "1m")))
    bars = pa.concat_tables(parts)
    reference = np.arange(ms_of(VOL_REFERENCE[0]), ms_of(VOL_REFERENCE[1]), 60 * MINUTE)
    labels, thresholds = {}, {}
    for symbol in ("BNBUSDT", "BTCUSDT"):
        b = bars.filter(pc.equal(bars["symbol"], symbol))
        open_ms, first_of = np.unique(b["open_time_ms"].to_numpy(), return_index=True)
        available = b["available_at_ms"].to_numpy()[first_of]
        close = np.array(b["close"].to_pylist(), dtype=np.float64)[first_of]
        median = float(np.nanmedian(trailing_day(open_ms, available, close, reference)[1]))
        ret, vol = trailing_day(open_ms, available, close, at_ms)
        trend = np.where(ret > TREND, "up", np.where(ret < -TREND, "down", "flat"))
        labels[f"{symbol[:3]} 24h trend"] = np.where(np.isnan(ret), "unknown", trend)
        labels[f"{symbol[:3]} 24h volatility"] = np.where(
            np.isnan(vol), "unknown", np.where(vol > median, "high", "low")
        )
        thresholds[symbol] = median
    return labels, thresholds


def data_report(path: Path) -> dict:
    features = pq.read_table(path / "features.parquet")
    classes = np.array(pq.read_table(path / "labels.parquet")["class"].to_pylist())
    days = np.array([day_of(t) for t in features["decision_ms"].to_numpy()])
    per_day = {
        d: tg.class_counts(classes[days == d]) | {"rows": int((days == d).sum())}
        for d in sorted(set(days))
    }
    names = [n for n in features.schema.names if n not in tg.KEY_COLUMNS]
    groups = {}
    for group, prefixes in FEATURE_GROUPS.items():
        cols = [n for n in names if n.startswith(prefixes)]
        nulls = sum(features[c].null_count for c in cols)
        groups[group] = {"features": len(cols), "missing": nulls / (len(cols) * features.num_rows)}
    return {
        "rows": features.num_rows,
        "classes": tg.class_counts(classes),
        "per_day": per_day,
        "missing_by_group": groups,
    }


def labels_for(path: Path, keys: list[tuple]) -> tuple[np.ndarray, np.ndarray]:
    """Classes and net results of another dataset's labels, matched by decision point."""
    features = pq.read_table(path / "features.parquet", columns=list(tg.KEY_COLUMNS[1:]))
    labels = pq.read_table(path / "labels.parquet")
    by_key = dict(
        zip(
            zip(*(features[c].to_pylist() for c in tg.KEY_COLUMNS[1:]), strict=True),
            zip(labels["class"].to_pylist(), labels["net_bnb"].to_pylist(), strict=True),
            strict=True,
        )
    )
    found = [by_key[k] for k in keys]  # a missing decision point is a defect: fail loudly
    return np.array([c for c, _ in found]), np.array([n for _, n in found])


def extra_slippage(classes: np.ndarray, net: np.ndarray, share: float) -> np.ndarray:
    """Worse price on both sides of a completed round trip (analytic, proceeds = net + cost)."""
    proceeds = np.maximum(net + BUY_BNB, 0.0)
    done = np.isin(classes, ("win", "loss"))
    return np.where(done, net - proceeds * (1 - (1 - share) ** 2), net)


def pair_facts(tables: Path, pairs: np.ndarray, quote: str = WBNB) -> dict[str, dict]:
    """First hour of each pair: opening liquidity, direct sellers, liquidity collapse."""
    wanted = pa.array(np.unique(pairs))
    created: dict[str, tuple[bool, int]] = {}
    for f in sorted((tables / "pairs").glob("*/*.parquet")):
        t = pq.ParquetFile(f).read(columns=["pair", "token0", "available_at_ms"])
        t = t.filter(pc.is_in(t["pair"], wanted))
        for p, token0, at in zip(*(t[c].to_pylist() for c in t.column_names), strict=True):
            created[p] = (token0 != quote, at)
    out = {p: {"opening": None, "sellers": set(), "peak": 0.0, "collapse_s": None} for p in created}
    columns = ["pair", "kind", "to", "reserve0", "reserve1", "amount0_in", "amount1_in"]
    wei = lambda b: int.from_bytes(b, "big") if b else 0  # noqa: E731
    # Partitions and rows are in arrival order, so syncs are seen in time order.
    for f in sorted((tables / "pair_events").glob("*/*.parquet")):
        t = pq.ParquetFile(f).read(columns=[*columns, "available_at_ms"])
        t = t.filter(pc.is_in(t["pair"], wanted)).sort_by(
            [("available_at_ms", "ascending")]
        )
        for p, kind, to, r0, r1, a0, a1, at in zip(
            *(t[c].to_pylist() for c in [*columns, "available_at_ms"]), strict=True
        ):
            token_is_0, born = created[p]
            fact = out[p]
            if at - born > 60 * MINUTE:
                continue
            if kind == "sync":
                reserve = wei(r1 if token_is_0 else r0) / 1e18
                if fact["opening"] is None and reserve >= GATE_LIQUIDITY:
                    fact["opening"] = round(reserve, 2)
                if reserve > fact["peak"]:
                    fact["peak"], fact["collapse_s"] = reserve, None
                elif fact["collapse_s"] is None and reserve < 0.2 * fact["peak"]:
                    fact["collapse_s"] = (at - born) / 1000
            elif kind == "swap" and to != PANCAKE_ROUTER and wei(a0 if token_is_0 else a1):
                fact["sellers"].add(to)
    return out


def repeat_operator(pairs: np.ndarray, facts: dict[str, dict]) -> np.ndarray:
    """Pairs that share a scripted trait with many others in `pairs`: the same opening
    liquidity, or a wallet that sells directly (not through the router)."""
    opening = Counter(facts[p]["opening"] for p in pairs)
    reach = Counter(w for p in set(pairs) for w in facts[p]["sellers"])
    return np.array(
        [
            (facts[p]["opening"] is not None and opening[facts[p]["opening"]] >= SERIAL)
            or any(reach[w] >= SERIAL for w in facts[p]["sellers"])
            for p in pairs
        ],
        dtype=bool,
    )


def snapshot_audit(tables: Path, pairs: np.ndarray) -> tuple[list[dict], dict[str, int]]:
    """Hindsight: what snapshots taken at any time said about each bought pair."""
    wanted = pa.array(np.unique(pairs))
    columns = ["pair", "sellable", "buy_tax_bps", "sell_tax_bps", "method", "bytecode_hash"]
    by_pair: dict[str, list[dict]] = {}
    for f in sorted((tables / "token_snapshots").glob("*/*.parquet")):
        t = pq.ParquetFile(f).read(columns=columns)
        for row in t.filter(pc.is_in(t["pair"], wanted)).to_pylist():
            by_pair.setdefault(row["pair"], []).append(row)
    facts = []
    for p in pairs:
        rows = by_pair.get(p, [])
        taxes = [
            max(r["buy_tax_bps"] or 0, r["sell_tax_bps"] or 0)
            for r in rows
            if r["method"] == "simulate_v1"
            and (r["buy_tax_bps"] is not None or r["sell_tax_bps"] is not None)
        ]
        said = {r["sellable"] for r in rows} - {None, "unknown"}
        facts.append(
            {
                "snapshot": bool(rows),
                "sellable": "no" if "no" in said else "yes" if "yes" in said else "unknown",
                "tax": max(taxes) if taxes else None,
                "code": rows[0]["bytecode_hash"] if rows else None,
            }
        )
    codes = Counter(f["code"] for f in facts if f["code"])
    return facts, dict(codes.most_common(3))


def audit(tables: Path, bought: dict, ds: tg.Dataset, pairs: np.ndarray, days: np.ndarray) -> dict:
    """Post hoc checks, added after the first results: who is behind what was bought."""
    every = np.unique(np.concatenate([pairs[rows] for rows in bought.values()]))
    paths = pair_facts(tables, every)
    out = {}
    for name, rows in bought.items():
        names = pairs[rows]
        snaps, codes = snapshot_audit(tables, names)
        repeat = repeat_operator(names, paths)
        yes = np.array([s["sellable"] == "yes" for s in snaps])
        collapse = [paths[p]["collapse_s"] for p in names]
        out[name] = {
            "buys": len(rows),
            "with_snapshot": sum(s["snapshot"] for s in snaps),
            "sellable": dict(Counter(s["sellable"] for s in snaps if s["snapshot"])),
            "tax_measured": sum(s["tax"] is not None for s in snaps),
            "tax_at_most_500_bps": sum(s["tax"] is not None and s["tax"] <= 500 for s in snaps),
            "unsellable_label_among_sellable_yes": int(
                (yes & (ds.classes[rows] == "unsellable")).sum()
            ),
            "top_bytecode_counts": list(codes.values()),
            "top_opening_liquidity": Counter(
                str(paths[p]["opening"]) for p in names
            ).most_common(3),
            "collapsed_within_1h": sum(c is not None for c in collapse),
            "median_collapse_s": float(np.median([c for c in collapse if c is not None] or [0])),
            "repeat_operator": summarize(ds.net_bnb[rows][repeat], days[rows][repeat]),
            "other_pairs": summarize(ds.net_bnb[rows][~repeat], days[rows][~repeat]),
        }
    return out


def score_folds(ds: tg.Dataset, models: Path, pairs: np.ndarray) -> dict:
    """Out-of-sample probability, fold number and signal of every test row."""
    rows = len(pairs)
    out = {
        "fold": np.zeros(rows, dtype=int),
        "raw": np.full(rows, np.nan),
        "p": np.full(rows, np.nan),
        "fires": np.zeros(rows, dtype=bool),
        "folds": {},
    }
    hp = json.loads((models / "report.json").read_text())["chosen_hyperparameters"]
    for fold, role in sorted(ds.folds.items()):
        folder = models / f"fold_{fold}"
        card = json.loads((folder / "model.json").read_text())
        if card["dataset_id"] != ds.dataset_id:
            raise tg.DatasetError(f"{folder} was trained on another dataset")
        valid = tg.trainable(ds, fold, 2)
        test_from = int(ds.decision_ms[valid[: len(valid) // 2]].max()) + ds.embargo_ms
        test = np.flatnonzero((role == 2) & (ds.decision_ms >= test_from))
        x = ds.x[test]
        raw = tg.onnx_scores(onnx.load(folder / "model.onnx"), x)
        c = card["calibration"]
        calibrator = cal.Calibrator(**{k: tuple(v) if k in "xy" else v for k, v in c.items()})
        p = calibrator.apply(raw)
        ev = p * card["mean_win_net_bnb"] + (1 - p) * card["mean_nonwin_net_bnb"]
        t = card["thresholds"]
        out["fold"][test], out["raw"][test], out["p"][test] = fold, raw, p
        out["fires"][test] = (
            scorable(x, ds.feature_names, card)
            & (p >= t["min_probability"])
            & (ev > t["min_expected_value_bnb"])
        )
        train = tg.trainable(ds, fold, 1)
        booster = tg.fit(ds, train, hp, card["seed"]).booster_
        gain = booster.feature_importance("gain")
        top = np.argsort(-gain, kind="stable")[:8]
        won = ds.classes[train] == "win"
        out["folds"][fold] = {
            "test_from_ms": test_from,
            "valid_from_ms": int(ds.decision_ms[role == 2].min()),
            "valid_to_ms": int(ds.decision_ms[role == 2].max()) + 1,
            "test_to_ms": int(ds.decision_ms[test].max()) + 1,
            "train_rows": int(len(train)),
            "train_base_rate": float(won.mean()),
            "calibration": c["kind"],
            "mean_win_net_bnb": card["mean_win_net_bnb"],
            "mean_nonwin_net_bnb": card["mean_nonwin_net_bnb"],
            "top_gain_share": {ds.feature_names[i]: float(gain[i] / gain.sum()) for i in top},
        }
    return out


def model_metrics(ds: tg.Dataset, scored: dict, subset: np.ndarray) -> dict:
    """Row-level ranking and calibration on the trainable test rows of `subset`."""
    trainable = np.isin(ds.classes, tg.TRAIN_CLASSES) & subset
    out = {}
    for name, fold_mask in [("all", scored["fold"] > 0)] + [
        (str(f), scored["fold"] == f) for f in scored["folds"]
    ]:
        rows = np.flatnonzero(trainable & fold_mask)
        if len(rows) == 0:
            out[name] = {"rows": 0}
            continue
        y = (ds.classes[rows] == "win").astype(int)
        base = np.array([scored["folds"][f]["train_base_rate"] for f in scored["fold"][rows]])
        precision, k = cal.precision_at_top_decile(scored["raw"][rows], y)
        top = rows[np.argsort(-scored["raw"][rows], kind="stable")[:k]]
        out[name] = {
            "rows": int(len(rows)),
            "base_rate": float(y.mean()),
            "brier_base_rate": float(np.mean((base - y) ** 2)),
            "brier_raw": cal.brier(scored["raw"][rows], y),
            "brier_calibrated": cal.brier(scored["p"][rows], y),
            "auc": float(roc_auc_score(y, scored["raw"][rows])) if 0 < y.sum() < len(y) else None,
            "precision_top_decile": precision,
            "top_decile_rows": k,
            "top_decile_mean_net_bnb": float(ds.net_bnb[top].mean()),
        }
    return out


def evaluate(args: argparse.Namespace) -> dict:
    ds = tg.load_dataset(args.dataset)
    features = pq.read_table(args.dataset / "features.parquet", columns=list(tg.KEY_COLUMNS))
    pairs = np.array(features["pair"].to_pylist())
    ages = features["age_index"].to_numpy()
    at = ds.decision_ms
    scored = score_folds(ds, args.models, pairs)
    column = {n: ds.x[:, i].astype(np.float64) for i, n in enumerate(ds.feature_names)}
    test = scored["fold"] > 0
    sells = np.zeros(len(pairs), dtype=int)
    sells[test] = sells_before(args.tables, pairs[test], at[test])
    gate = (sells >= GATE_SELLS) & (column["liquidity_bnb"] >= GATE_LIQUIDITY)
    sellable = column["sellable"]
    passes_filter = (
        (column["liquidity_bnb"] >= 2.0)
        & (column["buy_tax_bps"] <= 500)
        & (column["sell_tax_bps"] <= 500)
        & (column["lp_burned_share_bps"] >= 5_000)
        & ((sellable == 1.0) | ((sellable != 0.0) & (sells >= GATE_SELLS)))
    )
    days = np.array([day_of(t) for t in at])

    fired = scored["fires"]

    def policies(
        classes: np.ndarray, net: np.ndarray, age_mask: np.ndarray
    ) -> dict[str, np.ndarray]:
        sent = test & age_mask & attempted_rows(classes, net)
        young = sent & (ages <= 1)
        return {
            "model_signal": first_per_pair(sent & fired, pairs),
            "model_signal_gated": first_per_pair(sent & fired & gate, pairs),
            "buy_every_new_pair": first_per_pair(young, pairs),
            "filtered_new_pair": first_per_pair(young & passes_filter, pairs),
            "buy_every_gated": first_per_pair(sent & gate, pairs),
        }

    def stats(rows: np.ndarray, classes: np.ndarray, net: np.ndarray) -> dict:
        s = summarize(net[rows], days[rows])
        s["unsellable_share"] = float((classes[rows] == "unsellable").mean()) if len(rows) else None
        return s

    everything = np.ones(len(pairs), dtype=bool)
    base = policies(ds.classes, ds.net_bnb, everything)
    headline = {}
    for name, rows in base.items():
        headline[name] = stats(rows, ds.classes, ds.net_bnb) | {
            "folds": {
                str(f): stats(rows[scored["fold"][rows] == f], ds.classes, ds.net_bnb)
                for f in scored["folds"]
            }
        }

    labels, thresholds = regimes(args.klines, at)
    liquidity = np.array(LIQUIDITY_NAMES)[
        np.searchsorted(LIQUIDITY_EDGES, column["liquidity_bnb"], side="right")
    ]
    liquidity = np.where(np.isnan(column["liquidity_bnb"]), "unknown", liquidity)
    hours = (at // (60 * MINUTE)) % 24
    labels |= {
        "liquidity (BNB)": liquidity,
        "UTC hours": np.array([f"{h // 6 * 6:02d}-{h // 6 * 6 + 6:02d}" for h in hours]),
        "UTC day": days,
    }
    shown = ("model_signal", "model_signal_gated", "buy_every_gated", "buy_every_new_pair")
    scenarios = {
        dimension: {
            str(value): {
                name: stats(base[name][values[base[name]] == value], ds.classes, ds.net_bnb)
                for name in shown
            }
            for value in sorted(set(values[test]))
        }
        for dimension, values in labels.items()
    }
    scenarios["pair age"] = {
        label: {
            name: stats(rows, ds.classes, ds.net_bnb)
            for name, rows in policies(ds.classes, ds.net_bnb, ages == i).items()
            # The baselines' own window is 2 to 10 minutes; older ages are gated only.
            if name in shown and (i <= 1 or name != "buy_every_new_pair")
        }
        for i, label in enumerate(AGES)
    }

    keys = list(zip(pairs.tolist(), ages.tolist(), at.tolist(), strict=True))
    test_rows = np.flatnonzero(test)
    costs = {}
    variants = {"default": (ds.classes, ds.net_bnb)}
    for spec in args.cost:
        name, path = spec.split("=", 1)
        classes, net = ds.classes.copy(), ds.net_bnb.copy()
        classes[test_rows], net[test_rows] = labels_for(Path(path), [keys[i] for i in test_rows])
        variants[name] = (classes, net)
    variants["extra 5% slippage per side (analytic)"] = (
        ds.classes,
        extra_slippage(ds.classes, ds.net_bnb, EXTRA_SLIPPAGE),
    )
    for name, (classes, net) in variants.items():
        costs[name] = {
            policy: stats(rows, classes, net)
            for policy, rows in policies(classes, net, everything).items()
            if policy in shown
        }

    signals_on_unknown = int((test & scored["fires"] & (ds.classes == "unknown")).sum())
    bought = base["model_signal"]
    runs = replay_summary([Path(p) for p in args.runs], scored["folds"])
    return {
        "dataset_id": ds.dataset_id,
        "seed": SEED,
        "data": data_report(args.dataset),
        "folds": {str(k): v for k, v in scored["folds"].items()},
        "model_metrics": model_metrics(ds, scored, everything),
        "model_metrics_gated": model_metrics(ds, scored, gate),
        "test_rows": int(test.sum()),
        "gated_test_rows": int((test & gate).sum()),
        "signals_on_unknown_rows": signals_on_unknown,
        "model_buys": {
            "by_age": {a: int((ages[bought] == i).sum()) for i, a in enumerate(AGES)},
            "gated": int(gate[bought].sum()),
            "tax_measured": int((~np.isnan(column["buy_tax_bps"][bought])).sum()),
            "liquidity_at_least_2_bnb": int((column["liquidity_bnb"][bought] >= 2).sum()),
            "sells_at_least_3": int((sells[bought] >= GATE_SELLS).sum()),
        },
        "volatility_thresholds": thresholds,
        "headline": headline,
        "scenarios": scenarios,
        "costs": costs,
        "post_hoc_audit": audit(
            args.tables,
            {n: base[n] for n in ("model_signal", "buy_every_new_pair")},
            ds,
            pairs,
            days,
        ),
        "replay": runs,
        "replay_checks": replay_checks(args.tables, runs, set(pairs[bought].tolist())),
    }


def replay_summary(dirs: list[Path], folds: dict) -> list[dict]:
    """Replay run folders, matched to a fold by the range start; `oos` = bought in the test part."""
    out = []
    for run in sorted(p for d in dirs for p in d.glob("*/run.json")):
        meta = json.loads(run.read_text())
        metrics = json.loads((run.parent / "metrics.json").read_text())
        start = meta["range"]["from_ms"]
        fold = next((f for f, v in folds.items() if v["valid_from_ms"] == start), None)
        if fold is None:
            continue
        pnl: dict[str, int] = {}
        entry: dict[str, int] = {}
        with (run.parent / "trades.csv").open() as f:
            for row in csv.DictReader(f):
                if row["outcome"].startswith("rejected"):
                    continue
                pnl[row["pair"]] = pnl.get(row["pair"], 0) + int(row["pnl_wei"])
                if row["side"] == "buy":
                    entry.setdefault(row["pair"], int(row["time_ms"]))
        oos = [p for p, t in entry.items() if t >= folds[fold]["test_from_ms"]]
        out.append(
            {
                "strategy": meta["strategy"],
                "fold": fold,
                "no_risk": meta["diagnostic_no_risk"],
                "intents": metrics["intents"],
                "filled": metrics["trade_count"],
                "closed": metrics["closed_trades"],
                "wins": metrics["winning_trades"],
                "net_bnb": int(metrics["net_result"]["wei"]) / 1e18,
                "rejected": metrics["rejected_orders"],
                "oos_pairs": oos,
                "oos_net": [pnl[p] / 1e18 for p in oos],
                "oos_days": [day_of(entry[p]) for p in oos],
            }
        )
    return out


def replay_checks(tables: Path, runs: list[dict], policy_pairs: set[str]) -> dict:
    """Pooled out-of-sample replay results, parity with the dataset policy, and who is
    behind the buys the risk engine approved."""
    pooled = {}
    for strategy, no_risk in sorted({(r["strategy"], r["no_risk"]) for r in runs}):
        group = [r for r in runs if r["strategy"] == strategy and r["no_risk"] == no_risk]
        net = np.array([v for r in group for v in r["oos_net"]])
        days = np.array([d for r in group for d in r["oos_days"]])
        pooled[f"{strategy} ({'no risk' if no_risk else 'risk engine'})"] = summarize(net, days)
    bought = {
        no_risk: [
            p
            for r in runs
            if r["strategy"] == "model_signal" and r["no_risk"] == no_risk
            for p in r["oos_pairs"]
        ]
        for no_risk in (True, False)
    }
    out = {"pooled": pooled}
    if bought[True]:
        out["policy_pairs"] = len(policy_pairs)
        out["policy_pairs_also_bought_by_replay"] = len(policy_pairs & set(bought[True]))
    if bought[False]:
        names = np.array(bought[False])
        facts = pair_facts(tables, names)
        collapse = [facts[p]["collapse_s"] for p in names if facts[p]["collapse_s"] is not None]
        out["approved_by_risk"] = {
            "buys": len(names),
            "repeat_operator": int(repeat_operator(names, facts).sum()),
            "top_opening_liquidity": Counter(
                str(facts[p]["opening"]) for p in names
            ).most_common(3),
            "collapsed_within_1h": len(collapse),
            "median_collapse_s": float(np.median(collapse or [0])),
        }
    return out


def cell(s: dict) -> str:
    if not s or s["n"] == 0:
        return "0 | - | - | -"
    interval = s["mean_ci"]
    text = f"[{interval[0] * 1000:+.2f}, {interval[1] * 1000:+.2f}]" if interval else "-"
    mark = " (insufficient)" if s["insufficient"] else ""
    return f"{s['n']}{mark} | {s['mean'] * 1000:+.2f} {text} | {s['total']:+.4f} | {s['win']:.2f}"


def table(rows: dict[str, dict]) -> str:
    head = (
        "| Slice | Policy | n | Net per attempt, mBNB [95% CI] | Total BNB | Win rate |\n"
        "|---|---|---|---|---|---|"
    )
    body = [f"| {k} | {p} | {cell(s)} |" for k, group in rows.items() for p, s in group.items()]
    return "\n".join([head, *body])


def markdown(report: dict) -> str:
    out = ["## Headline", table({"all test rows": report["headline"]})]
    out += [
        "## Per fold",
        table(
            {
                f"fold {f}": {p: s["folds"][f] for p, s in report["headline"].items()}
                for f in report["folds"]
            }
        ),
    ]
    for dimension, rows in report["scenarios"].items():
        out += [f"## {dimension}", table(rows)]
    out += ["## Costs", table(report["costs"])]
    groups = ("repeat_operator", "other_pairs")
    out += [
        "## Post hoc: scripted operators",
        table({p: {g: a[g] for g in groups} for p, a in report["post_hoc_audit"].items()}),
    ]
    if report["replay_checks"]["pooled"]:
        out += ["## Replay, out of sample", table({"replay": report["replay_checks"]["pooled"]})]
    return "\n\n".join(out) + "\n"


def main(argv: list[str] | None = None) -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    for name in ("dataset", "models", "tables", "klines", "out"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--cost", action="append", default=[], help="name=<dataset dir>")
    parser.add_argument("--runs", action="append", default=[], help="folder of replay runs")
    args = parser.parse_args(argv)
    report = evaluate(args)
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / "report.json").write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
    (args.out / "tables.md").write_text(markdown(report))
    print(json.dumps(report["headline"], indent=2))


if __name__ == "__main__":
    main()
