"""Portfolio-aware execution test of the frozen ``rank_objective`` predictions.

Protocol written before running: ``.docs/research/daytrade-hold.md`` (look 11 on the
2022-07-01 to 2023-12-31 development period). Development data only; the sealed period
2024-01-01 to 2025-05-31 is not read and no data is downloaded.

Usage: uv run python daytrade_hold.py
"""

from __future__ import annotations

import json
import sys

import numpy as np

import daytrade_experts as e
import daytrade_futures as d

BASE_COST = 0.0006  # 5 bps taker fee + 1 bp slippage/spread per side
STRESS_COST = 0.0011  # 5 bps taker fee + 6 bps slippage/spread per side
LEGS = 3
LOOK = 11
TAIL = 0.05 / 22  # 99.55% two-sided, corrected for 11 looks
CONTROL_DRAWS = 1000
START_EQUITY = 1.0
DRAWDOWN_LIMIT = -0.40
EXPERTS = d.CACHE / "experts"
OUT = d.CACHE / "hold"
OUT.mkdir(parents=True, exist_ok=True)

SLOT_DTYPE = np.dtype([
    ("hour", "i4"),
    ("equity_start", "f8"),
    ("equity_end", "f8"),
    ("gross", "f8"),
    ("funding", "f8"),
    ("cost", "f8"),
    ("net", "f8"),
    ("turnover", "f8"),
    ("orders", "i4"),
    ("forced", "i4"),
])

ORDER_DTYPE = np.dtype([
    ("hour", "i4"),
    ("sym", "i4"),
    ("side", "i1"),
    ("delta", "f8"),
    ("notional", "f8"),
    ("cost", "f8"),
])


def slot_hours() -> np.ndarray:
    """Decision hours of the six development quarters (every 8 h from 2022-07-01)."""
    start = d.quarter_bounds(2022, 7)[0]
    return np.arange(start, d.H_COUNT, 8, dtype=np.int64)


def slot_targets(
    ds: dict, pred: np.ndarray, hour: int, legs: int = LEGS
) -> tuple[np.ndarray, np.ndarray] | None:
    """Top ``legs`` longs and bottom ``legs`` shorts from eligible predictions at ``hour``."""
    idx = np.flatnonzero(ds["allowed"][hour] & np.isfinite(pred[hour]))
    if len(idx) < 2 * legs:
        return None
    order = idx[np.argsort(pred[hour, idx], kind="stable")]
    return order[-legs:], order[:legs]


def _orders_array(rows: list[tuple]) -> np.ndarray:
    return np.array(rows, dtype=ORDER_DTYPE) if rows else np.array([], dtype=ORDER_DTYPE)


def simulate(
    ds: dict,
    pred: np.ndarray,
    hours: np.ndarray,
    cost_per_side: float = BASE_COST,
    legs: int = LEGS,
    start_equity: float = START_EQUITY,
) -> dict:
    """Run the portfolio-aware delta-rebalance simulation on one cost scenario.

    At every slot the target notional is equity / (2 * legs) per valid selected leg. Only
    the signed quantity difference is traded at the slot open, paying one cost per side on
    the absolute traded notional. Positions continue across slots unless force-closed by a
    missing exit open (last close with a 1% adverse penalty) or liquidated on the last slot.
    """
    n_sym = len(ds["symbols"])
    hours = np.asarray(hours, dtype=np.int64)
    qty = np.zeros(n_sym)
    mark = np.full(n_sym, np.nan)
    equity = float(start_equity)
    slots: list[tuple] = []
    orders: list[tuple] = []
    last_hour = int(hours[-1])

    for h_raw in hours:
        h = int(h_raw)
        e_start = equity
        gross_pnl = 0.0
        funding_pnl = 0.0
        costs = 0.0
        turnover = 0.0
        n_orders = 0
        n_forced = 0

        target = slot_targets(ds, pred, h, legs)
        if target is not None:
            longs, shorts = target
            desired = np.zeros(n_sym)
            entries = ds["entry"][h]
            for j, side in [(j, 1) for j in longs] + [(j, -1) for j in shorts]:
                px = entries[j]
                if np.isfinite(px) and px > 0:
                    desired[j] = side * e_start / (2.0 * legs * px)
            for j in range(n_sym):
                px = entries[j]
                if not (np.isfinite(px) and px > 0):
                    continue
                delta = desired[j] - qty[j]
                if delta != 0.0:
                    notional = abs(delta) * px
                    c = notional * cost_per_side
                    costs += c
                    turnover += notional
                    n_orders += 1
                    orders.append((h, j, 1 if delta > 0 else -1, delta, notional, c))
                    qty[j] = desired[j]

        for j in range(n_sym):
            q = qty[j]
            if q == 0.0:
                continue
            px_in = ds["entry"][h, j]
            if not (np.isfinite(px_in) and px_in > 0):
                px_in = mark[j]
            if not (np.isfinite(px_in) and px_in > 0):
                continue
            exit_raw = ds["exit_raw"][h, j]
            if np.isfinite(exit_raw) and exit_raw > 0:
                px_out = float(exit_raw)
                forced = False
            else:
                lc = ds["last_close"][h, j]
                base_px = float(lc) if np.isfinite(lc) and lc > 0 else px_in
                px_out = base_px * (1.0 - np.sign(q) * 0.01)
                forced = True
            gross_pnl += q * (px_out - px_in)
            rate = ds["funding"][h, j]
            if np.isfinite(rate):
                funding_pnl -= q * px_in * float(rate)
            mark[j] = px_out
            if forced:
                c = abs(q) * px_out * cost_per_side
                costs += c
                n_forced += 1
                qty[j] = 0.0
                mark[j] = np.nan

        if h == last_hour:
            for j in range(n_sym):
                q = qty[j]
                if q == 0.0:
                    continue
                px_out = mark[j]
                if not (np.isfinite(px_out) and px_out > 0):
                    px_out = ds["exit_raw"][h, j]
                if not (np.isfinite(px_out) and px_out > 0):
                    px_out = ds["entry"][h, j]
                c = abs(q) * float(px_out) * cost_per_side
                costs += c
                qty[j] = 0.0
                mark[j] = np.nan

        e_end = e_start + gross_pnl + funding_pnl - costs
        net = e_end / e_start - 1.0
        slots.append((
            h, e_start, e_end, gross_pnl / e_start, funding_pnl / e_start,
            costs / e_start, net, turnover / e_start, n_orders, n_forced,
        ))
        equity = e_end

    return {
        "slots": np.array(slots, dtype=SLOT_DTYPE),
        "orders": _orders_array(orders),
        "final_equity": equity,
    }


def random_control(
    ds: dict,
    pred: np.ndarray,
    hours: np.ndarray,
    cost_per_side: float = BASE_COST,
    draws: int = CONTROL_DRAWS,
    legs: int = LEGS,
    start_equity: float = START_EQUITY,
    seed: int = d.SEED + 1,
) -> np.ndarray:
    """Mean net per slot of matched random long/short assignments (one value per draw).

    Keeps the six model-selected symbols and schedule of every slot; randomly assigns three
    of those six long and three short, and runs the same portfolio-aware delta simulation
    with the same costs, funding, forced exits and final liquidation. Vectorized over draws.
    """
    rng = np.random.default_rng(seed)
    n_sym = len(ds["symbols"])
    hours = np.asarray(hours, dtype=np.int64)
    qty = np.zeros((draws, n_sym))
    equity = np.full(draws, float(start_equity))
    returns = np.zeros((draws, len(hours)))
    prev_active = np.array([], dtype=np.int64)
    last_hour = int(hours[-1])

    for k, h_raw in enumerate(hours):
        h = int(h_raw)
        e_start = equity.copy()
        target = slot_targets(ds, pred, h, legs)
        if target is not None:
            longs, shorts = target
            symbols = np.concatenate([shorts, longs])
            active = (
                np.union1d(prev_active, symbols) if len(prev_active) else symbols.copy()
            )
            pos = np.searchsorted(active, symbols)
            score = rng.random((draws, len(symbols)))
            long_cols = np.argsort(score, axis=1)[:, :legs]
            signs = -np.ones((draws, len(symbols)))
            signs[np.arange(draws)[:, None], long_cols] = 1.0
            entry_a = ds["entry"][h, active]
            valid_a = np.isfinite(entry_a) & (entry_a > 0)
            target_entry = entry_a[pos]
            valid_t = np.isfinite(target_entry) & (target_entry > 0)
            safe_entry = np.where(valid_t, target_entry, 1.0)
            amount = e_start[:, None] / (2.0 * legs * safe_entry[None, :])
            desired = np.zeros((draws, len(active)))
            desired[:, pos] = np.where(valid_t[None, :], signs * amount, 0.0)
            if not valid_t.all():
                # Cannot trade a target without a valid open price: keep any held quantity.
                for local_i, col in enumerate(pos):
                    if not valid_t[local_i]:
                        desired[:, col] = qty[:, active[col]]
            price = np.where(valid_a, entry_a, 0.0)
            delta = desired - qty[:, active]
            equity -= (np.abs(delta) * price[None, :]).sum(axis=1) * cost_per_side
            qty[:, active] = desired
            prev_active = symbols
        else:
            active = prev_active
            if len(active) == 0:
                returns[:, k] = 0.0
                continue

        entry_a = ds["entry"][h, active]
        valid_a = np.isfinite(entry_a) & (entry_a > 0)
        entry_px = np.where(valid_a, entry_a, 0.0)
        exit_a = ds["exit_raw"][h, active]
        lc_a = ds["last_close"][h, active]
        fund_a = ds["funding"][h, active]
        exit_valid = np.isfinite(exit_a) & (exit_a > 0)
        lc_valid = np.isfinite(lc_a) & (lc_a > 0)
        qty_a = qty[:, active]
        sgn = np.sign(qty_a)
        base_exit = np.where(exit_valid, exit_a, np.where(lc_valid, lc_a, entry_px))
        exit_px = np.where(
            exit_valid[None, :], exit_a[None, :], base_exit[None, :] * (1.0 - sgn * 0.01)
        )
        gross = (qty_a * (exit_px - entry_px[None, :])).sum(axis=1)
        fund_rate = np.where(np.isfinite(fund_a), fund_a, 0.0)
        funding = -(qty_a * entry_px[None, :] * fund_rate[None, :]).sum(axis=1)
        forced_mask = (~exit_valid[None, :]) & (qty_a != 0.0)
        exit_cost = (
            np.abs(qty_a) * exit_px * cost_per_side * forced_mask
        ).sum(axis=1)
        equity += gross + funding - exit_cost
        qty_a = np.where(forced_mask, 0.0, qty_a)
        qty[:, active] = qty_a

        if h == last_hour:
            liq_cost = (np.abs(qty_a) * exit_px * cost_per_side).sum(axis=1)
            equity -= liq_cost
            qty[:, active] = 0.0

        returns[:, k] = equity / e_start - 1.0

    return returns.mean(axis=1)


def slot_metrics(sim: dict) -> dict:
    """Summarize one simulation path: returns, bootstrap interval, halves, quarters, risk."""
    slots = sim["slots"]
    orders = sim["orders"]
    hours = slots["hour"].astype(np.int64)
    net = slots["net"]
    gross = slots["gross"]
    funding = slots["funding"]
    cost = slots["cost"]
    week, n_week = e.week_index(hours)
    _, ci_lo, ci_hi = e.block_means(net, week, n_week, TAIL)
    order_hours = orders["hour"].astype(np.int64)
    traded_weeks = 0
    if len(order_hours):
        ow, _ = e.week_index(order_hours)
        traded_weeks = int(len(np.unique(ow)))
    eq = np.cumprod(1.0 + net)
    dd = float((eq / np.maximum.accumulate(np.r_[1.0, eq])[1:] - 1.0).min())
    ordered = np.sort(net)
    k = max(1, int(np.floor(len(ordered) * 0.01)))
    trimmed = ordered[k:-k] if len(ordered) > 2 * k else ordered
    geo_bps = float((np.exp(np.mean(np.log1p(net))) - 1.0) * 1e4)

    halves = {}
    for label, mask in (
        ("2022-H2", hours < 365 * 24),
        ("2023", hours >= 365 * 24),
    ):
        sub = net[mask]
        halves[label] = {
            "slots": int(len(sub)),
            "net_bps": float(sub.mean() * 1e4) if len(sub) else float("nan"),
            "gross_bps": float(gross[mask].mean() * 1e4) if len(sub) else float("nan"),
            "funding_bps": float(funding[mask].mean() * 1e4) if len(sub) else float("nan"),
            "fee_bps": float(cost[mask].mean() * 1e4) if len(sub) else float("nan"),
            "compounded_pct": (
                float((np.prod(1.0 + sub) - 1.0) * 100.0) if len(sub) else float("nan")
            ),
        }

    quarters = []
    for year, month in d.FOLDS[:-1]:
        a, b = d.quarter_bounds(year, month)
        mask = (hours >= a) & (hours < b)
        if mask.any():
            sub = net[mask]
            quarters.append({
                "quarter": f"{year}-{month:02d}",
                "slots": int(len(sub)),
                "net_bps": float(sub.mean() * 1e4),
                "gross_bps": float(gross[mask].mean() * 1e4),
                "funding_bps": float(funding[mask].mean() * 1e4),
                "fee_bps": float(cost[mask].mean() * 1e4),
                "compounded_pct": float((np.prod(1.0 + sub) - 1.0) * 100.0),
            })
    worst_quarter = (
        min(quarters, key=lambda x: x["net_bps"])
        if quarters
        else {"quarter": "", "net_bps": float("nan")}
    )
    e_start = slots["equity_start"]
    return {
        "orders": int(len(orders)),
        "slots": int(len(slots)),
        "weeks": int(n_week),
        "traded_weeks": traded_weeks,
        "gross_bps": float(gross.mean() * 1e4),
        "funding_bps": float(funding.mean() * 1e4),
        "fee_bps": float(cost.mean() * 1e4),
        "net_bps": float(net.mean() * 1e4),
        "ci995_bps": [float(ci_lo * 1e4), float(ci_hi * 1e4)],
        "geo_bps": geo_bps,
        "compounded_pct": float((eq[-1] - 1.0) * 100.0),
        "worst_dd": dd,
        "trimmed_bps": float(trimmed.mean() * 1e4),
        "forced_exits": int(slots["forced"].sum()),
        "turnover_mean_x": float(slots["turnover"].mean()),
        "turnover_total": float((slots["turnover"] * e_start).sum()),
        "fees_total": float((cost * e_start).sum()),
        "halves": halves,
        "quarters": quarters,
        "worst_quarter": {
            "quarter": worst_quarter["quarter"],
            "net_bps": float(worst_quarter["net_bps"]),
        },
    }


def evaluate_marks(base: dict, stress: dict, control: np.ndarray) -> dict:
    """Add control, stress and the pre-registered pass marks to the base metrics."""
    control_p975 = float(np.percentile(control, 97.5) * 1e4)
    res = dict(base)
    res["stress_net_bps"] = stress["net_bps"]
    res["stress_ci995_bps"] = stress["ci995_bps"]
    res["stress_compounded_pct"] = stress["compounded_pct"]
    res["control_mean_bps"] = float(control.mean() * 1e4)
    res["control_97_5_bps"] = control_p975
    res["control_max_bps"] = float(control.max() * 1e4)
    half22 = res["halves"]["2022-H2"]
    half23 = res["halves"]["2023"]
    res["pass_trades"] = res["orders"] >= 1500 and res["traded_weeks"] >= 60
    res["pass_net"] = res["net_bps"] > 0
    res["pass_ci"] = res["ci995_bps"][0] > 0
    res["pass_halves"] = (
        half22["net_bps"] > 0
        and half23["net_bps"] > 0
        and half22["compounded_pct"] > 0
        and half23["compounded_pct"] > 0
    )
    res["pass_trimmed"] = res["trimmed_bps"] > 0
    res["pass_stress"] = res["stress_ci995_bps"][0] > 0
    res["pass_control"] = res["net_bps"] > control_p975
    res["pass_dd"] = res["worst_dd"] > DRAWDOWN_LIMIT
    res["pass_compounded"] = res["compounded_pct"] > 0
    keys = (
        "pass_trades", "pass_net", "pass_ci", "pass_halves", "pass_trimmed",
        "pass_stress", "pass_control", "pass_dd", "pass_compounded",
    )
    res["passed"] = all(bool(res[k]) for k in keys)
    return res


def details_control(control: np.ndarray) -> dict:
    return {
        "mean_bps": float(control.mean() * 1e4),
        "p97_5_bps": float(np.percentile(control, 97.5) * 1e4),
        "max_bps": float(control.max() * 1e4),
        "min_bps": float(control.min() * 1e4),
    }


def markdown(res: dict) -> str:
    h22 = res["halves"]["2022-H2"]
    h23 = res["halves"]["2023"]
    qrows = "\n".join(
        f"| {q['quarter']} | {q['slots']} | {q['gross_bps']:+.2f} | "
        f"{q['funding_bps']:+.2f} | {q['fee_bps']:+.2f} | {q['net_bps']:+.2f} | "
        f"{q['compounded_pct']:+.2f}% |"
        for q in res["quarters"]
    )
    marks = [
        ("Orders >= 1,500 and traded weeks >= 60", res["pass_trades"]),
        ("Mean net > 0", res["pass_net"]),
        ("99.55% weekly-block lower bound > 0", res["pass_ci"]),
        ("2022-H2 and 2023 positive (mean and compounded)", res["pass_halves"]),
        ("Trimmed mean > 0", res["pass_trimmed"]),
        ("Stress 99.55% lower bound > 0", res["pass_stress"]),
        ("Mean net > matched random control 97.5th percentile", res["pass_control"]),
        ("Worst drawdown > -40%", res["pass_dd"]),
        ("Compounded development return > 0", res["pass_compounded"]),
    ]
    mrows = "\n".join(f"| {name} | {'PASS' if ok else 'fail'} |" for name, ok in marks)
    return (
        "# Day-trade hold test: result\n\n"
        f"Prediction: frozen rank_objective. Look: {LOOK}. "
        f"Base cost {BASE_COST * 1e4:.0f} bps/side; stress {STRESS_COST * 1e4:.0f} bps/side.\n\n"
        "| Metric | Base | Stress |\n|---|---:|---:|\n"
        f"| Executed leg orders | {res['orders']} | {res['orders']} |\n"
        f"| Slots | {res['slots']} | {res['stress_slots']} |\n"
        f"| Weeks (traded) | {res['weeks']} ({res['traded_weeks']}) | "
        f"{res['stress_weeks']} ({res['traded_weeks']}) |\n"
        f"| Gross bps/slot | {res['gross_bps']:+.2f} | {res['stress_gross_bps']:+.2f} |\n"
        f"| Funding bps/slot | {res['funding_bps']:+.2f} | {res['stress_funding_bps']:+.2f} |\n"
        f"| Fees bps/slot | {res['fee_bps']:+.2f} | {res['stress_fee_bps']:+.2f} |\n"
        f"| Net bps/slot | {res['net_bps']:+.2f} | {res['stress_net_bps']:+.2f} |\n"
        f"| 99.55% interval bps | [{res['ci995_bps'][0]:+.2f}, {res['ci995_bps'][1]:+.2f}] | "
        f"[{res['stress_ci995_bps'][0]:+.2f}, {res['stress_ci995_bps'][1]:+.2f}] |\n"
        f"| Geometric mean bps/slot | {res['geo_bps']:+.2f} | {res['stress_geo_bps']:+.2f} |\n"
        f"| Compounded return | {res['compounded_pct']:+.2f}% | "
        f"{res['stress_compounded_pct']:+.2f}% |\n"
        f"| Worst drawdown | {res['worst_dd'] * 100:.2f}% | "
        f"{res['stress_worst_dd'] * 100:.2f}% |\n"
        f"| Trimmed mean bps/slot | {res['trimmed_bps']:+.2f} | "
        f"{res['stress_trimmed_bps']:+.2f} |\n"
        f"| Forced exits | {res['forced_exits']} | {res['stress_forced_exits']} |\n"
        f"| Mean turnover (x equity/slot) | {res['turnover_mean_x']:.3f} | "
        f"{res['stress_turnover_mean_x']:.3f} |\n"
        f"| Matched control mean / 97.5th pct | {res['control_mean_bps']:+.2f} / "
        f"{res['control_97_5_bps']:+.2f} | - |\n\n"
        "Halves:\n\n"
        "| Period | Slots | Net bps/slot | Compounded |\n|---|---:|---:|---:|\n"
        f"| 2022-H2 | {h22['slots']} | {h22['net_bps']:+.2f} | "
        f"{h22['compounded_pct']:+.2f}% |\n"
        f"| 2023 | {h23['slots']} | {h23['net_bps']:+.2f} | "
        f"{h23['compounded_pct']:+.2f}% |\n\n"
        "Quarters:\n\n"
        "| Quarter | Slots | Gross bps | Funding bps | Fee bps | Net bps | Compounded |\n"
        "|---|---:|---:|---:|---:|---:|---:|\n"
        f"{qrows}\n\n"
        "Pass marks:\n\n"
        "| Mark | Result |\n|---|---|\n"
        f"{mrows}\n\n"
        f"Overall: **{'PASS' if res['passed'] else 'fail'}**.\n"
    )


def main() -> None:
    ds = d.dataset()
    pred = np.load(EXPERTS / "rank_objective-pred.npy")
    hours = slot_hours()
    base_sim = simulate(ds, pred, hours, BASE_COST)
    stress_sim = simulate(ds, pred, hours, STRESS_COST)
    base = slot_metrics(base_sim)
    stress = slot_metrics(stress_sim)
    control = random_control(ds, pred, hours, BASE_COST, CONTROL_DRAWS, LEGS)
    res = evaluate_marks(base, stress, control)
    for prefix, m in (("stress_", stress),):
        res[f"{prefix}slots"] = m["slots"]
        res[f"{prefix}weeks"] = m["weeks"]
        res[f"{prefix}gross_bps"] = m["gross_bps"]
        res[f"{prefix}funding_bps"] = m["funding_bps"]
        res[f"{prefix}fee_bps"] = m["fee_bps"]
        res[f"{prefix}geo_bps"] = m["geo_bps"]
        res[f"{prefix}worst_dd"] = m["worst_dd"]
        res[f"{prefix}trimmed_bps"] = m["trimmed_bps"]
        res[f"{prefix}forced_exits"] = m["forced_exits"]
        res[f"{prefix}turnover_mean_x"] = m["turnover_mean_x"]
    payload = {
        "protocol": "daytrade-hold.md",
        "look": LOOK,
        "prediction": "rank_objective",
        "base_cost_side_bps": BASE_COST * 1e4,
        "stress_cost_side_bps": STRESS_COST * 1e4,
        "tail": TAIL,
        "control_draws": CONTROL_DRAWS,
        "base": res,
        "stress": stress,
        "control": {
            "mean_bps": details_control(control)["mean_bps"],
            "p97_5_bps": details_control(control)["p97_5_bps"],
            "max_bps": details_control(control)["max_bps"],
            "min_bps": details_control(control)["min_bps"],
        },
    }
    (OUT / "results.json").write_text(json.dumps(payload, indent=2))
    (OUT / "results.md").write_text(markdown(res))
    np.save(OUT / "slots.npy", base_sim["slots"])
    np.save(OUT / "orders.npy", base_sim["orders"])
    np.save(OUT / "stress-slots.npy", stress_sim["slots"])
    np.save(OUT / "control.npy", control)
    print(markdown(res), flush=True)
    print(json.dumps({k: res[k] for k in (
        "orders", "slots", "weeks", "traded_weeks", "gross_bps", "funding_bps",
        "fee_bps", "net_bps", "ci995_bps", "geo_bps", "compounded_pct", "worst_dd",
        "trimmed_bps", "stress_net_bps", "stress_ci995_bps", "control_97_5_bps",
        "passed",
    )}, indent=2), flush=True)


if __name__ == "__main__":
    np.seterr(invalid="ignore", divide="ignore")
    sys.exit(main())
