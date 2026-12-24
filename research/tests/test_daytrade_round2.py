"""Checks for the round-2 confidence-filter helpers (no local data needed)."""

from __future__ import annotations

import numpy as np
import pytest

import daytrade_round2 as r


def test_spread_of_legs_one_and_three():
    p = np.array([-3.0, -1.0, 0.5, 2.0, 4.0, 9.0])
    assert r.spread_of(p, 1) == pytest.approx(12.0)
    assert r.spread_of(p, 3) == pytest.approx((9.0 + 4.0 + 2.0) / 3 - (-3.0 - 1.0 + 0.5) / 3)


def test_filter_spreads_is_causal_and_respects_warmup():
    slots = np.arange(6)
    spreads = np.array([10.0, 1.0, 2.0, 3.0, 0.5, 0.25])
    chosen = r.filter_spreads(slots, spreads, 0.5, warmup=2)
    assert chosen.tolist() == [3]
    changed = spreads.copy()
    changed[4:] = 1000.0
    again = r.filter_spreads(slots, changed, 0.5, warmup=2)
    # changing later spreads can change later choices but not the choices up to slot 3
    assert again[again < 4].tolist() == [3]


def test_slot_spreads_only_uses_slot_hours_and_eligible_rows():
    ds = {
        "allowed": np.ones((17, 3), bool),
        "symbols": ["A", "B", "C"],
    }
    ds["allowed"][8, 0] = False
    pred = np.zeros((17, 3))
    pred[0] = [1.0, 2.0, 4.0]
    pred[8] = [-5.0, 0.0, 5.0]
    slots, spreads = r.slot_spreads(ds, pred, 1, 0, 17)
    assert slots.tolist() == [0, 8, 16]
    assert spreads[0] == pytest.approx(3.0)
    assert spreads[1] == pytest.approx(5.0)  # symbol 0 is not allowed at hour 8
