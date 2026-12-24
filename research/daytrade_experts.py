"""Optimization round for the 30-futures day-trade learner.

Protocol (six variants, fixed before running): ``.docs/research/daytrade-experts.md``.
Development only on 2022-07-01 to 2023-12-31; the sealed period is not touched.

Usage: uv run python daytrade_experts.py
"""

from __future__ import annotations

import json
import sys

import lightgbm as lgb
import numpy as np

import daytrade_futures as d

BASE = dict(d.LGB_PARAMS)
TUNED = dict(
    objective="l2", num_leaves=8, max_depth=4, min_child_samples=5000, n_estimators=150,
    learning_rate=0.02, colsample_bytree=0.7, subsample=0.7, subsample_freq=1, reg_lambda=1.0,
    seed=7, num_threads=6, deterministic=True, force_col_wise=True, verbose=-1,
)
SHALLOW = dict(
    objective="l2", num_leaves=4, max_depth=2, min_child_samples=5000, n_estimators=300,
    learning_rate=0.03, colsample_bytree=0.8, subsample=0.8, subsample_freq=1, reg_lambda=1.0,
    seed=7, num_threads=6, deterministic=True, force_col_wise=True, verbose=-1,
)
RANK = dict(
    objective="lambdarank", num_leaves=15, n_estimators=100, learning_rate=0.02,
    min_child_samples=2000, label_gain=[0, 1, 3, 7, 15], seed=7, num_threads=6,
    deterministic=True, force_col_wise=True, verbose=-1,
)
VARIANTS = ("small_trees", "shallow_trees", "rank_objective", "moe_regime", "moe_tier", "top_one")
H_START = d.quarter_bounds(2022, 7)[0]
OUT = d.CACHE / "experts"
OUT.mkdir(parents=True, exist_ok=True)


def train_l2(ds: dict, mask: np.ndarray, params: dict) -> lgb.LGBMRegressor:
    rows = np.argwhere(mask)
    model = lgb.LGBMRegressor(**params)
    model.fit(ds["X"][rows[:, 0], rows[:, 1]], ds["target"][rows[:, 0], rows[:, 1]])
    return model


def predict_model(ds: dict, model, start: int, end: int) -> np.ndarray:
    return d.predict_quarter(ds, model, start, end)


def regime_bits(ds: dict, start: int | None = None, end: int | None = None,
                median_vol: float | None = None) -> np.ndarray:
    """Two-bit regime per hour: market 24 h return sign and vol above/below median."""
    names = ds["names"]
    i_ret = names.index("mean_ret_288")
    i_vol = names.index("mean_vol_288")
    sl = slice(start, end)
    mret = ds["X"][sl, :, i_ret][:, 0]
    mvol = ds["X"][sl, :, i_vol][:, 0]
    if median_vol is None:
        median_vol = float(np.nanmedian(mvol))
    up = np.nan_to_num(mret, nan=0.0) >= 0.0
    high = np.nan_to_num(mvol, nan=median_vol) >= median_vol
    return (up.astype(np.int64) * 2 + high.astype(np.int64))


def predict_rank(ds: dict, mask: np.ndarray, start: int, end: int) -> np.ndarray:
    hh, ss, lab, groups = [], [], [], []
    for h in np.flatnonzero(mask.any(axis=1)):
        syms = np.flatnonzero(mask[h])
        if len(syms) < 6:
            continue
        y = ds["target"][h, syms]
        order = np.argsort(np.argsort(y, kind="stable"), kind="stable")
        label = np.minimum((order * 5) // len(syms), 4)
        hh.append(np.full(len(syms), h))
        ss.append(syms)
        lab.append(label)
        groups.append(len(syms))
    hh = np.concatenate(hh)
    ss = np.concatenate(ss)
    model = lgb.LGBMRanker(**RANK)
    model.fit(ds["X"][hh, ss], np.concatenate(lab), group=groups)
    return predict_model(ds, model, start, end)


def predict_moe_regime(ds: dict, mask: np.ndarray, start: int, end: int) -> np.ndarray:
    train_hours = np.flatnonzero(mask.any(axis=1))
    med = float(np.nanmedian(ds["X"][train_hours, 0, ds["names"].index("mean_vol_288")]))
    train_regime = regime_bits(ds, 0, d.H_COUNT, med)
    models = {}
    for k in range(4):
        sub = mask & (train_regime[:, None] == k)
        if sub.sum() < 10_000:
            sub = mask
        models[k] = train_l2(ds, sub, BASE)
    out = np.full((end - start, ds["X"].shape[1]), np.nan)
    valid = d._valid_features(ds, start, end)
    test_regime = regime_bits(ds, start, end, med)
    for k in range(4):
        ok = valid & (test_regime[:, None] == k)
        rows = np.argwhere(ok)
        if len(rows):
            out[rows[:, 0], rows[:, 1]] = models[k].predict(
                ds["X"][start:end][rows[:, 0], rows[:, 1]]
            )
    return out


def predict_moe_tier(ds: dict, mask: np.ndarray, start: int, end: int) -> np.ndarray:
    cheap_all = np.isfinite(ds["cost"]) & (ds["cost"] < 0.00095)
    models = {}
    for k in range(2):
        sub = mask & (cheap_all if k == 0 else ~cheap_all)
        if sub.sum() < 10_000:
            sub = mask
        models[k] = train_l2(ds, sub, BASE)
    out = np.full((end - start, ds["X"].shape[1]), np.nan)
    valid = d._valid_features(ds, start, end)
    cheap = cheap_all[start:end]
    for k in range(2):
        ok = valid & (cheap if k == 0 else ~cheap)
        rows = np.argwhere(ok)
        if len(rows):
            out[rows[:, 0], rows[:, 1]] = models[k].predict(
                ds["X"][start:end][rows[:, 0], rows[:, 1]]
            )
    return out


def predict_quarter_variant(ds: dict, variant: str, start: int, end: int) -> np.ndarray:
    if variant == "top_one":
        return predict_linear(ds, start, end)
    mask = d.training_mask(ds, start)
    if variant == "small_trees":
        return predict_model(ds, train_l2(ds, mask, TUNED), start, end)
    if variant == "shallow_trees":
        return predict_model(ds, train_l2(ds, mask, SHALLOW), start, end)
    if variant == "rank_objective":
        return predict_rank(ds, mask, start, end)
    if variant == "moe_regime":
        return predict_moe_regime(ds, mask, start, end)
    if variant == "moe_tier":
        return predict_moe_tier(ds, mask, start, end)
    raise ValueError(variant)


def predict_linear(ds: dict, start: int, end: int) -> np.ndarray:
    mask = d.training_mask(ds, start)
    rows = np.argwhere(mask)
    model = lgb.LGBMRegressor(**BASE)
    model.fit(ds["X"][rows[:, 0], rows[:, 1]], ds["target"][rows[:, 0], rows[:, 1]])
    return predict_model(ds, model, start, end)


def predictions(ds: dict, variant: str) -> np.ndarray:
    pred = np.full((d.H_COUNT, len(ds["symbols"])), np.nan)
    for year, month in d.FOLDS[:-1]:
        start, end = d.quarter_bounds(year, month)
        pred[start:end] = predict_quarter_variant(ds, variant, start, end)
        print(f"  {variant} {year}-{month:02d} done", flush=True)
    return pred


def week_index(hours: np.ndarray) -> tuple[np.ndarray, int]:
    raw = (hours.astype(np.int64) + 24 * 5) // (7 * 24)
    _, inv = np.unique(raw, return_inverse=True)
    return inv, int(inv.max()) + 1


def block_means(
    net: np.ndarray, week: np.ndarray, n_week: int, tail: float
) -> tuple[float, float, float]:
    total = np.bincount(week, weights=net, minlength=n_week)
    count = np.bincount(week, minlength=n_week)
    rng = np.random.default_rng(7)
    draws = rng.integers(0, n_week, (10_000, n_week))
    means = total[draws].sum(1) / np.maximum(count[draws].sum(1), 1)
    lo, hi = np.percentile(means, [tail * 100, 100 - tail * 100])
    return float(means.mean()), float(lo), float(hi)


def score(ds: dict, pred: np.ndarray, variant: str) -> dict:
    legs = 1 if variant == "top_one" else 3
    trades = d.trade_slots(ds, pred[H_START:], H_START, legs=legs)
    net = trades["net"]
    gross = trades["gross"]
    week, n_week = week_index(trades["hour"])
    _, lo975, hi975 = block_means(net, week, n_week, 0.025)
    _, lo_adj, hi_adj = block_means(net, week, n_week, 0.05 / 12)
    stress = gross + trades["funding"] - 2 * d.STRESS
    _, st_lo975, _ = block_means(stress, week, n_week, 0.025)
    _, st_lo_adj, _ = block_means(stress, week, n_week, 0.05 / 12)
    y2022 = net[trades["hour"] < 365 * 24]
    y2023 = net[trades["hour"] >= 365 * 24]
    ordered = np.sort(net)
    k = max(1, int(np.floor(len(ordered) * 0.01)))
    trimmed = ordered[k:-k]
    slot_hours = np.unique(trades["hour"])
    slots = np.array([net[trades["hour"] == h].mean() for h in slot_hours])
    eq = np.cumprod(1 + slots)
    dd = float((eq / np.maximum.accumulate(np.r_[1.0, eq])[1:] - 1).min())
    # per-quarter net
    quarter_net = []
    for year, month in d.FOLDS[:-1]:
        a, b = d.quarter_bounds(year, month)
        m = (trades["hour"] >= a) & (trades["hour"] < b)
        if m.any():
            quarter_net.append((f"{year}-{month:02d}", float(net[m].mean() * 1e4)))
    worst = min(quarter_net, key=lambda x: x[1])
    control = d.random_control(ds, trades, legs=legs)
    ok = d._valid_features(ds, H_START, d.H_COUNT) & np.isfinite(ds["target"][H_START:])
    rc = d.rank_corr(pred[H_START:][ok], ds["target"][H_START:][ok])
    res = {
        "variant": variant,
        "trades": int(len(net)),
        "weeks": int(n_week),
        "gross_bps": float(gross.mean() * 1e4),
        "net_bps": float(net.mean() * 1e4),
        "ci975": [float(lo975 * 1e4), float(hi975 * 1e4)],
        "ci_adj": [float(lo_adj * 1e4), float(hi_adj * 1e4)],
        "net_2022h2_bps": float(y2022.mean() * 1e4),
        "net_2023_bps": float(y2023.mean() * 1e4),
        "trimmed_bps": float(trimmed.mean() * 1e4),
        "stress_lo975_bps": float(st_lo975 * 1e4),
        "stress_lo_adj_bps": float(st_lo_adj * 1e4),
        "funding_bps": float(trades["funding"].mean() * 1e4),
        "rank_corr": rc,
        "worst_dd": dd,
        "worst_quarter": worst,
        "quarter_net_bps": quarter_net,
        "control_mean_bps": float(control.mean() * 1e4),
        "control_97_5_bps": float(np.percentile(control, 97.5) * 1e4),
        "forced": int(trades["forced"].sum()),
    }
    res["pass_trades"] = len(net) >= 1500 and n_week >= 60
    res["pass_net"] = bool(net.mean() > 0)
    res["pass_ci_adj"] = bool(lo_adj > 0)
    res["pass_halves"] = bool(y2022.mean() > 0 and y2023.mean() > 0)
    res["pass_trimmed"] = bool(trimmed.mean() > 0)
    res["pass_stress_adj"] = bool(st_lo_adj > 0)
    res["pass_control"] = bool(net.mean() > np.percentile(control, 97.5))
    res["pass_dd"] = bool(dd > -0.40)
    res["passed"] = all(
        res[k] for k in (
            "pass_trades", "pass_net", "pass_ci_adj", "pass_halves", "pass_trimmed",
            "pass_stress_adj", "pass_control", "pass_dd",
        )
    )
    np.save(OUT / f"{variant}-trades.npy", trades)
    np.save(OUT / f"{variant}-pred.npy", pred)
    return res


def markdown(rows: list[dict]) -> str:
    lines = [
        "| Variant | Trades | Gross bps | Net bps | 99.17% interval | 2022-H2 / 2023 bps "
        "| Trimmed | Stress adj lo | Rank corr | Worst dd | Worst quarter | Control 97.5 | Pass |",
        "|---|---:|---:|---:|---|---:|---:|---:|---:|---:|---|---:|---|",
    ]
    for r in rows:
        lines.append(
            f"| {r['variant']} | {r['trades']} | {r['gross_bps']:+.2f} | {r['net_bps']:+.2f} "
            f"| [{r['ci_adj'][0]:+.2f}, {r['ci_adj'][1]:+.2f}] "
            f"| {r['net_2022h2_bps']:+.2f} / {r['net_2023_bps']:+.2f} "
            f"| {r['trimmed_bps']:+.2f} | {r['stress_lo_adj_bps']:+.2f} "
            f"| {r['rank_corr']:+.3f} | {r['worst_dd'] * 100:.1f}% "
            f"| {r['worst_quarter'][0]} {r['worst_quarter'][1]:+.1f} "
            f"| {r['control_97_5_bps']:+.1f} | {'PASS' if r['passed'] else 'fail'} |"
        )
    return "\n".join(lines) + "\n"


def main() -> None:
    ds = d.dataset()
    print("baseline reference check", flush=True)
    rows = []
    for variant in VARIANTS:
        print(f"running {variant}", flush=True)
        pred = predictions(ds, variant)
        res = score(ds, pred, variant)
        print(json.dumps({k: res[k] for k in (
            "variant", "trades", "gross_bps", "net_bps", "ci_adj", "net_2022h2_bps",
            "net_2023_bps", "trimmed_bps", "stress_lo_adj_bps", "rank_corr", "worst_dd",
            "control_97_5_bps", "passed",
        )}), flush=True)
        rows.append(res)
    (OUT / "results.json").write_text(json.dumps(rows, indent=2))
    (OUT / "results.md").write_text(markdown(rows))
    print(markdown(rows))


if __name__ == "__main__":
    np.seterr(invalid="ignore", divide="ignore")
    sys.exit(main())
