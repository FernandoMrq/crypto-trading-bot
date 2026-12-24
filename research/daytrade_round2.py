"""Second day-trade optimization round: corrected fees and confidence filter.

Protocol: ``.docs/research/daytrade-round2.md``. Development only on 2022-07-01 to 2023-12-31;
the sealed period is not touched.

Usage: uv run python daytrade_round2.py
"""

from __future__ import annotations

import json
import sys

import numpy as np

import daytrade_experts as e
import daytrade_futures as d

VARIANTS = {
    "rank_quarter": ("rank_objective", 3, 0.75),
    "rank_half": ("rank_objective", 3, 0.50),
    "base_quarter": ("top_one", 3, 0.75),
    "base_top1_half": ("top_one", 1, 0.50),
}
BASE_COST = 0.0006  # 5 bps taker fee + 1 bp slippage/spread
STRESS_COST = 0.0011  # 5 bps taker fee + 6 bps slippage/spread
WARMUP = 10
H_START = d.quarter_bounds(2022, 7)[0]
TAIL = 0.0025  # 99.5% two-sided, corrected for 10 looks
OUT = d.CACHE / "round2"
OUT.mkdir(parents=True, exist_ok=True)
EXPERTS = d.CACHE / "experts"


def spread_of(p: np.ndarray, legs: int) -> float:
    order = np.argsort(p, kind="stable")
    if legs == 1:
        return float(p[order[-1]] - p[order[0]])
    return float(p[order[-legs:]].mean() - p[order[:legs]].mean())


def filter_spreads(
    slots: np.ndarray, spreads: np.ndarray, quantile: float, warmup: int = WARMUP
) -> np.ndarray:
    """Causal expanding-quantile filter inside one quarter (no current/future threshold)."""
    prior: list[float] = []
    chosen: list[int] = []
    for slot, spread in zip(slots, spreads, strict=True):
        if len(prior) >= warmup:
            threshold = float(np.quantile(prior, quantile))
            if spread >= threshold:
                chosen.append(int(slot))
        prior.append(float(spread))
    return np.array(chosen, dtype=np.int64)


def slot_spreads(
    ds: dict, pred: np.ndarray, legs: int, start: int, end: int
) -> tuple[np.ndarray, np.ndarray]:
    slots, spreads = [], []
    for h in range(start, end):
        if h % 8 != 0:
            continue
        idx = np.flatnonzero(ds["allowed"][h] & np.isfinite(pred[h]))
        if len(idx) < 2 * legs:
            continue
        slots.append(h)
        spreads.append(spread_of(pred[h, idx], legs))
    return np.array(slots, dtype=np.int64), np.array(spreads, dtype=np.float64)


def select_slots(ds: dict, pred: np.ndarray, legs: int, quantile: float) -> np.ndarray:
    chosen = np.zeros(d.H_COUNT, dtype=bool)
    for year, month in d.FOLDS[:-1]:
        start, end = d.quarter_bounds(year, month)
        slots, spreads = slot_spreads(ds, pred, legs, start, end)
        chosen[filter_spreads(slots, spreads, quantile)] = True
    return chosen


def trade_filtered(
    ds: dict, pred: np.ndarray, legs: int, selected: np.ndarray
) -> tuple[np.ndarray, dict]:
    p = pred.copy()
    p[~selected] = np.nan
    ds_cost = dict(ds)
    ds_cost["cost"] = np.full(ds["cost"].shape, BASE_COST)
    trades = d.trade_slots(ds_cost, p[H_START:], H_START, legs=legs)
    return trades, ds_cost


def block_means_tail(net: np.ndarray, week: np.ndarray, n_week: int, tail: float):
    return e.block_means(net, week, n_week, tail)


def score(ds: dict, pred: np.ndarray, variant: str) -> dict:
    pred_name, legs, quantile = VARIANTS[variant]
    selected = select_slots(ds, pred, legs, quantile)
    trades, ds_cost = trade_filtered(ds, pred, legs, selected)
    if len(trades) == 0:
        return {"variant": variant, "passed": False, "trades": 0}
    net = trades["net"]
    gross = trades["gross"]
    fund = trades["funding"]
    pre = gross + fund
    week, n_week = e.week_index(trades["hour"])
    _, lo975, hi975 = block_means_tail(net, week, n_week, 0.025)
    _, lo995, hi995 = block_means_tail(net, week, n_week, TAIL)
    stress = pre - 2 * STRESS_COST
    _, st_lo995, _ = block_means_tail(stress, week, n_week, TAIL)
    y2022 = net[trades["hour"] < 365 * 24]
    y2023 = net[trades["hour"] >= 365 * 24]
    ordered = np.sort(net)
    k = max(1, int(np.floor(len(ordered) * 0.01)))
    trimmed = ordered[k:-k] if len(ordered) > 2 * k else ordered
    slot_hours = np.unique(trades["hour"])
    slots = np.array([net[trades["hour"] == h].mean() for h in slot_hours])
    eq = np.cumprod(1 + slots)
    dd = float((eq / np.maximum.accumulate(np.r_[1.0, eq])[1:] - 1).min())
    quarter_net = []
    for year, month in d.FOLDS[:-1]:
        a, b = d.quarter_bounds(year, month)
        m = (trades["hour"] >= a) & (trades["hour"] < b)
        if m.any():
            quarter_net.append((f"{year}-{month:02d}", float(net[m].mean() * 1e4)))
    worst = min(quarter_net, key=lambda x: x[1]) if quarter_net else ("", float("nan"))
    control = d.random_control(ds_cost, trades, legs=legs)
    ok = d._valid_features(ds, H_START, d.H_COUNT) & np.isfinite(ds["target"][H_START:])
    rc = d.rank_corr(pred[H_START:][ok], ds["target"][H_START:][ok])
    pre_bps = float(pre.mean() * 1e4)
    res = {
        "variant": variant,
        "prediction": pred_name,
        "legs": legs,
        "quantile": quantile,
        "trades": int(len(net)),
        "weeks": int(n_week),
        "gross_bps": float(gross.mean() * 1e4),
        "funding_bps": float(fund.mean() * 1e4),
        "pre_cost_bps": pre_bps,
        "cost_side_bps": BASE_COST * 1e4,
        "net_bps": float(net.mean() * 1e4),
        "ci975": [float(lo975 * 1e4), float(hi975 * 1e4)],
        "ci995": [float(lo995 * 1e4), float(hi995 * 1e4)],
        "net_2022h2_bps": float(y2022.mean() * 1e4) if len(y2022) else float("nan"),
        "net_2023_bps": float(y2023.mean() * 1e4) if len(y2023) else float("nan"),
        "trimmed_bps": float(trimmed.mean() * 1e4),
        "stress_lo995_bps": float(st_lo995 * 1e4),
        "breakeven_cost_side_bps": pre_bps / 2,
        "maker2_net_bps": pre_bps - 4.0,
        "maker_bnb_net_bps": pre_bps - 3.6,
        "rank_corr": rc,
        "worst_dd": dd,
        "worst_quarter": worst,
        "quarter_net_bps": quarter_net,
        "control_mean_bps": float(control.mean() * 1e4),
        "control_97_5_bps": float(np.percentile(control, 97.5) * 1e4),
        "forced": int(trades["forced"].sum()),
        "long_gross_bps": float(trades[trades["side"] == 1]["gross"].mean() * 1e4),
        "long_net_bps": float(trades[trades["side"] == 1]["net"].mean() * 1e4),
        "short_gross_bps": float(trades[trades["side"] == -1]["gross"].mean() * 1e4),
        "short_net_bps": float(trades[trades["side"] == -1]["net"].mean() * 1e4),
    }
    res["pass_trades"] = len(net) >= 1500 and n_week >= 60
    res["pass_net"] = bool(net.mean() > 0)
    res["pass_ci"] = bool(lo995 > 0)
    res["pass_halves"] = bool(len(y2022) and len(y2023) and y2022.mean() > 0 and y2023.mean() > 0)
    res["pass_trimmed"] = bool(trimmed.mean() > 0)
    res["pass_stress"] = bool(st_lo995 > 0)
    res["pass_control"] = bool(net.mean() > np.percentile(control, 97.5))
    res["pass_dd"] = bool(dd > -0.40)
    res["passed"] = all(
        res[k]
        for k in (
            "pass_trades", "pass_net", "pass_ci", "pass_halves", "pass_trimmed",
            "pass_stress", "pass_control", "pass_dd",
        )
    )
    np.save(OUT / f"{variant}-trades.npy", trades)
    np.save(OUT / f"{variant}-pred.npy", pred)
    return res


def fee_scenarios() -> list[dict]:
    rows = json.loads((EXPERTS / "results.json").read_text())
    scenarios = [
        ("zero", 0.0),
        ("maker_bnb", 1.8),
        ("maker", 2.0),
        ("taker_bnb", 4.5),
        ("taker", 5.0),
        ("taker_bnb_slip1", 5.5),
        ("base_taker_slip1", 6.0),
        ("stress_fee_slip6", 11.0),
        ("old_cheap", 8.0),
        ("old_dear", 11.0),
    ]
    out = []
    for r in rows:
        v = r["variant"]
        t = np.load(EXPERTS / f"{v}-trades.npy")
        pre = t["gross"] + t["funding"]
        week, n_week = e.week_index(t["hour"])
        _, lo995, _ = block_means_tail(pre, week, n_week, TAIL)
        row = {
            "variant": v,
            "pre_cost_bps": float(pre.mean() * 1e4),
            "pre_cost_lo995_bps": float(lo995 * 1e4),
            "breakeven_cost_side_bps": float(pre.mean() * 0.5 * 1e4),
            "scenarios": {},
        }
        for name, cost in scenarios:
            net = float(pre.mean() * 1e4 - 2 * cost)
            row["scenarios"][name] = net
        out.append(row)
    return out


def markdown(rows: list[dict]) -> str:
    lines = [
        "| Variant | Trades | Gross | Funding | Net @6/side | 99.5% interval | "
        "2022-H2 / 2023 | Trimmed | Stress 99.5% lo | Rank corr | Worst dd | Worst quarter | "
        "Control 97.5 | Pass |",
        "|---|---:|---:|---:|---:|---|---:|---:|---:|---:|---:|---|---:|---|",
    ]
    for r in rows:
        lines.append(
            f"| {r['variant']} | {r['trades']} | {r['gross_bps']:+.2f} | "
            f"{r['funding_bps']:+.2f} | {r['net_bps']:+.2f} | "
            f"[{r['ci995'][0]:+.2f}, {r['ci995'][1]:+.2f}] | "
            f"{r['net_2022h2_bps']:+.2f} / {r['net_2023_bps']:+.2f} | "
            f"{r['trimmed_bps']:+.2f} | {r['stress_lo995_bps']:+.2f} | "
            f"{r['rank_corr']:+.3f} | {r['worst_dd'] * 100:.1f}% | "
            f"{r['worst_quarter'][0]} {r['worst_quarter'][1]:+.1f} | "
            f"{r['control_97_5_bps']:+.1f} | {'PASS' if r['passed'] else 'fail'} |"
        )
    return "\n".join(lines) + "\n"


def fee_markdown(rows: list[dict]) -> str:
    names = list(rows[0]["scenarios"])
    lines = [
        "| Variant | Pre-cost | Breakeven/side | " + " | ".join(names) + " |",
        "|---|---:|---:|" + "---:|" * len(names),
    ]
    for r in rows:
        vals = " | ".join(f"{r['scenarios'][n]:+.2f}" for n in names)
        lines.append(
            f"| {r['variant']} | {r['pre_cost_bps']:+.2f} | "
            f"{r['breakeven_cost_side_bps']:.2f} | {vals} |"
        )
    return "\n".join(lines) + "\n"


def main() -> None:
    ds = d.dataset()
    fee_rows = fee_scenarios()
    print("Fee scenarios (net bps per trade at flat cost per side):", flush=True)
    print(fee_markdown(fee_rows), flush=True)
    rows = []
    for variant in VARIANTS:
        pred_name = VARIANTS[variant][0]
        pred = np.load(EXPERTS / f"{pred_name}-pred.npy")
        print(f"running {variant}", flush=True)
        res = score(ds, pred, variant)
        print(json.dumps({k: res[k] for k in (
            "variant", "trades", "gross_bps", "funding_bps", "net_bps", "ci995",
            "net_2022h2_bps", "net_2023_bps", "trimmed_bps", "stress_lo995_bps",
            "rank_corr", "worst_dd", "control_97_5_bps", "passed",
        )}), flush=True)
        rows.append(res)
    payload = {"variants": rows, "fee_scenarios": fee_rows}
    (OUT / "results.json").write_text(json.dumps(payload, indent=2))
    (OUT / "results.md").write_text(markdown(rows))
    (OUT / "fee-scenarios.md").write_text(fee_markdown(fee_rows))
    print(markdown(rows), flush=True)


if __name__ == "__main__":
    np.seterr(invalid="ignore", divide="ignore")
    sys.exit(main())
