"""Checks for the portfolio-aware hold simulation (no local market data needed)."""

from __future__ import annotations

import numpy as np
import pytest

import daytrade_hold as h


def make_dataset(n_hours: int = 33, n_sym: int = 6) -> dict:
    entry = np.full((n_hours, n_sym), 100.0)
    return {
        "symbols": [f"S{i}USDT" for i in range(n_sym)],
        "allowed": np.ones((n_hours, n_sym), bool),
        "entry": entry.copy(),
        "exit_raw": entry.copy(),
        "last_close": np.full((n_hours, n_sym), np.nan),
        "funding": np.zeros((n_hours, n_sym)),
    }


def constant_pred(n_hours: int = 33, n_sym: int = 6) -> np.ndarray:
    pred = np.zeros((n_hours, n_sym))
    pred[:] = np.arange(n_sym, dtype=float)
    return pred


def test_slot_targets_top_and_bottom_three():
    ds = make_dataset()
    pred = constant_pred()
    longs, shorts = h.slot_targets(ds, pred, 0)
    assert shorts.tolist() == [0, 1, 2]
    assert longs.tolist() == [3, 4, 5]
    pred[0] = [5, 4, 3, 2, 1, 0]
    longs, shorts = h.slot_targets(ds, pred, 0)
    assert sorted(shorts.tolist()) == [3, 4, 5]
    assert sorted(longs.tolist()) == [0, 1, 2]
    ds["allowed"][0, 1] = False
    ds["allowed"][0, 2] = False
    assert h.slot_targets(ds, pred, 0) is None


def test_continuation_trades_only_delta_with_zero_cost():
    ds = make_dataset()
    pred = constant_pred()
    hours = np.array([0, 8, 16])
    sim = h.simulate(ds, pred, hours, cost_per_side=0.0)
    orders = sim["orders"]
    assert len(orders) == 6
    assert np.all(orders["hour"] == 0)
    assert np.sum(orders["side"] == 1) == 3
    assert np.sum(orders["side"] == -1) == 3
    assert orders["notional"].sum() == pytest.approx(1.0)
    assert np.allclose(orders["notional"], 1.0 / 6)
    assert np.allclose([s["orders"] for s in sim["slots"]], [6, 0, 0])
    assert np.allclose(sim["slots"]["net"], 0.0)
    assert sim["final_equity"] == pytest.approx(1.0)


def test_entry_and_final_liquidation_costs():
    ds = make_dataset()
    pred = constant_pred()
    sim = h.simulate(ds, pred, np.array([0]), cost_per_side=0.0006)
    assert len(sim["orders"]) == 6
    assert sim["slots"]["cost"][0] == pytest.approx(0.0012)
    assert sim["slots"]["net"][0] == pytest.approx(-0.0012)
    assert sim["final_equity"] == pytest.approx(0.9988)


def test_price_pnl_and_funding_signs():
    ds = make_dataset()
    pred = constant_pred()
    ds["exit_raw"][0, 3:] = 110.0  # longs selected: symbols 3, 4, 5
    ds["exit_raw"][0, :3] = 90.0  # shorts selected: symbols 0, 1, 2
    ds["funding"][0, 3:] = 0.01  # longs pay
    ds["funding"][0, :3] = 0.02  # shorts receive
    sim = h.simulate(ds, pred, np.array([0]), cost_per_side=0.0006)
    slot = sim["slots"][0]
    assert slot["gross"] == pytest.approx(0.10)
    assert slot["funding"] == pytest.approx(0.005)
    assert slot["cost"] == pytest.approx(0.0012)
    assert slot["net"] == pytest.approx(0.1038)
    assert sim["final_equity"] == pytest.approx(1.1038)


def test_forced_exit_missing_open_not_carried():
    ds = make_dataset()
    pred = constant_pred()
    ds["exit_raw"][0, 5] = np.nan
    ds["last_close"][0, 5] = 105.0
    hours = np.array([0, 8])
    sim = h.simulate(ds, pred, hours, cost_per_side=0.0006)
    assert sim["slots"]["forced"][0] == 1
    assert sim["slots"]["forced"][1] == 0
    # At slot 8 the same symbol is selected again: it must be re-bought after the forced close.
    assert np.any((sim["orders"]["hour"] == 8) & (sim["orders"]["sym"] == 5))
    # One-slot accounting of the adverse 1% penalty and forced exit fee.
    single = make_dataset()
    single["exit_raw"][0, 5] = np.nan
    single["last_close"][0, 5] = 105.0
    one = h.simulate(single, pred, np.array([0]), cost_per_side=0.0006)
    assert one["slots"]["forced"][0] == 1
    expected = (1 / 600) * 3.95 - 0.0006 - (1 / 600) * 103.95 * 0.0006 - 0.0005
    assert one["slots"]["net"][0] == pytest.approx(expected)


def test_forced_short_exit_penalty():
    ds = make_dataset()
    pred = constant_pred()
    ds["exit_raw"][0, 0] = np.nan
    ds["last_close"][0, 0] = 95.0
    one = h.simulate(ds, pred, np.array([0]), cost_per_side=0.0006)
    assert one["slots"]["forced"][0] == 1
    # short exit = 95 * 1.01 = 95.95; quantity = -1/600
    expected = (1 / 600) * 4.05 - 0.0006 - (1 / 600) * 95.95 * 0.0006 - 0.0005
    assert one["slots"]["net"][0] == pytest.approx(expected)


def test_fewer_than_six_eligible_keeps_positions_unchanged():
    ds = make_dataset()
    pred = constant_pred()
    hours = np.array([0, 8, 16])
    ds["allowed"][8, 0] = False
    ds["allowed"][8, 1] = False
    pred[8] = [0, 1, 2, 3, 4, 5]
    # Only four symbols are eligible at hour 8, so no rebalance can happen there.
    sim = h.simulate(ds, pred, hours, cost_per_side=0.0006)
    assert not np.any(sim["orders"]["hour"] == 8)
    assert np.any(sim["orders"]["hour"] == 16)
    assert sim["slots"]["orders"][1] == 0


def test_random_control_matches_cost_accounting_and_is_reproducible():
    ds = make_dataset()
    pred = constant_pred()
    hours = np.array([0])
    cost = 0.0006
    base = h.simulate(ds, pred, hours, cost_per_side=cost)
    control = h.random_control(ds, pred, hours, cost_per_side=cost, draws=20, seed=3)
    assert control.shape == (20,)
    expected = base["slots"]["net"][0]
    assert np.allclose(control, expected)
    again = h.random_control(ds, pred, hours, cost_per_side=cost, draws=20, seed=3)
    assert np.array_equal(control, again)


def test_slot_metrics_drawdown_and_marks():
    hours = h.slot_hours()
    ds = make_dataset(n_hours=int(hours[-1]) + 1)
    pred = constant_pred(n_hours=int(hours[-1]) + 1)
    sim = h.simulate(ds, pred, hours, cost_per_side=0.0, start_equity=1.0)
    # Flat prices and zero cost: every slot is exactly zero, so all marks of growth fail.
    metrics = h.slot_metrics(sim)
    assert metrics["slots"] == len(hours)
    assert metrics["net_bps"] == pytest.approx(0.0)
    assert metrics["worst_dd"] == pytest.approx(0.0)

    n = 4
    fake_slots = np.zeros(n, dtype=h.SLOT_DTYPE)
    fake_slots["hour"] = [0, 8, 16, 24]
    fake_slots["equity_start"] = 1.0
    fake_slots["gross"] = [0.1, -0.2, 0.05, 0.0]
    fake_slots["funding"] = 0.0
    fake_slots["cost"] = 0.0
    fake_slots["net"] = [0.1, -0.2, 0.05, 0.0]
    fake_orders = np.zeros(3, dtype=h.ORDER_DTYPE)
    fake_orders["hour"] = [0, 8, 16]
    fm = h.slot_metrics({"slots": fake_slots, "orders": fake_orders})
    assert fm["worst_dd"] == pytest.approx(-0.2)
    assert fm["gross_bps"] == pytest.approx(-125.0)

    # Positive constant returns pass every base metric when control and stress are weaker.
    slots = np.zeros(len(hours), dtype=h.SLOT_DTYPE)
    slots["hour"] = hours
    slots["equity_start"] = 1.0
    slots["gross"] = 2e-4
    slots["net"] = 1e-4
    slots["cost"] = 1e-4
    orders = np.zeros(len(hours), dtype=h.ORDER_DTYPE)
    orders["hour"] = hours
    good = h.slot_metrics({"slots": slots, "orders": orders})
    stress = dict(good)
    stress["ci995_bps"] = [0.5, 1.5]
    control = np.full(1000, 0.5e-4)  # 0.5 bps is below base net 1.0 bps
    res = h.evaluate_marks(good, stress, control)
    assert res["passed"] is True
    assert res["pass_ci"] and res["pass_halves"] and res["pass_stress"]
    bad_control = np.full(1000, 2.0e-4)
    res_bad = h.evaluate_marks(good, stress, bad_control)
    assert res_bad["pass_control"] is False
    assert res_bad["passed"] is False
