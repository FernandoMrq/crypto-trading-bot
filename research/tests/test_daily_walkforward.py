"""The two rules that keep the day-by-day test honest: no future rows, no hidden losses."""

from __future__ import annotations

import numpy as np
import pytest

import daily_walkforward as dw


def test_a_day_model_only_sees_labels_closed_before_the_day():
    start, embargo = dw.ns.ms_of("2026-12-05"), 31 * dw.ns.MINUTE
    step = 60_000
    decisions = np.arange(start - 3 * dw.DAY, start + dw.DAY, step)
    roles = dw.day_roles(decisions, start, embargo)
    train, calibration = decisions[roles == 1], decisions[roles == 2]
    assert train.max() + embargo < start - dw.DAY + step
    assert calibration.min() == start - dw.DAY
    assert calibration.max() + embargo < start
    assert not roles[decisions >= start].any()


def test_day_trades_counts_open_positions_as_lost_and_ignores_the_next_day():
    def row(time, side, pair, outcome, pnl, amount=0):
        return {"time_ms": str(time), "side": side, "pair": pair, "outcome": outcome,
                "pnl_wei": str(pnl), "amount_in_wei": str(amount)}  # fmt: skip

    e18 = 10**18
    rows = [
        row(10, "buy", "won", "filled", -1 * e18, 10 * e18),
        row(20, "buy", "open", "filled", -1 * e18, 10 * e18),
        row(30, "buy", "no", "rejected: risk: HighTax", 0),
        row(40, "sell", "won", "failedslippage", -1 * e18),
        row(110, "sell", "won", "filled", 5 * e18),
        row(120, "buy", "tomorrow", "filled", -1 * e18, 10 * e18),
        row(130, "sell", "tomorrow", "filled", 9 * e18),
    ]
    net, refused = dw.day_trades(rows, end_ms=100)
    assert net == pytest.approx([3.0, -11.0])
    assert dict(refused) == {"HighTax": 1}
