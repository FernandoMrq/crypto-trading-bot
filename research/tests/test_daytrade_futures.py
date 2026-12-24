"""Checks for the pre-registered 30-futures day-trade learner (no local data needed)."""

from __future__ import annotations

import numpy as np
import pytest

import daytrade_futures as d


def raw_series(seed: int = 1, n: int | None = None) -> dict[str, np.ndarray]:
    n = d.N_BARS if n is None else n
    rng = np.random.default_rng(seed)
    close = 100 * np.exp(np.cumsum(rng.normal(0, 0.002, n)))
    open_ = np.r_[close[0], close[:-1]]
    high = np.maximum(open_, close) * 1.002
    low = np.minimum(open_, close) * 0.998
    quote = rng.uniform(10, 100, n)
    raw = {
        "open": open_,
        "high": high,
        "low": low,
        "close": close,
        "quote": quote,
        "count": rng.uniform(5, 50, n),
        "taker_quote": quote * rng.uniform(0.3, 0.7, n),
        "oi": rng.uniform(1000, 5000, n),
        "ls_top": rng.uniform(0.5, 3, n),
        "ls_all": rng.uniform(0.5, 3, n),
        "taker_ls": rng.uniform(0.5, 3, n),
        "fund_event": np.zeros(n),
        "fund_seen": np.zeros(n, bool),
    }
    raw["fund_event"][::96] = 0.0001
    raw["fund_seen"][::96] = True
    return raw


def test_feature_names_are_unique_and_counted():
    assert len(d.NAMES) == 60 == len(set(d.NAMES))
    assert len(d.OWN_NAMES) == 36
    assert d.NAMES[: len(d.OWN_NAMES)] == d.OWN_NAMES


def test_own_features_do_not_change_when_future_bars_change():
    raw = raw_series()
    idx = d.hour_index()
    cut = int(idx[900])  # a decision bar in 2022
    later = {k: v.copy() for k, v in raw.items()}
    rng = np.random.default_rng(3)
    for key in ("open", "high", "low", "close", "quote", "count", "taker_quote"):
        later[key][cut + 1 :] *= rng.uniform(0.2, 5, d.N_BARS - cut - 1)
    for key in ("oi", "ls_top", "ls_all", "taker_ls"):
        later[key][cut + 1 :] *= rng.uniform(0.2, 5, d.N_BARS - cut - 1)
    later["fund_event"][cut + 1 :] = rng.uniform(-0.01, 0.01, d.N_BARS - cut - 1)
    later["fund_seen"][cut + 1 :] = True
    a, b = d.own_features(raw), d.own_features(later)
    keep = idx <= cut
    for name in d.OWN_NAMES:
        np.testing.assert_array_equal(
            a[name][idx[keep]], b[name][idx[keep]], err_msg=f"{name} saw the future"
        )


def test_metrics_are_used_one_bar_late():
    raw = raw_series(n=d.N_BARS)
    before = d.own_features(raw)
    cut = int(d.hour_index()[100])
    raw["oi"][cut] *= 2.0
    raw["oi"][cut - 1] *= 1.0
    after = d.own_features(raw)
    # the feature at the same decision bar uses the previous bar, not the bar at cut
    np.testing.assert_array_equal(
        before["oi_chg_12"][d.hour_index()[60:101]], after["oi_chg_12"][d.hour_index()[60:101]]
    )


def make_mini_ds():
    hours = 17
    n_sym = 8
    allowed = np.ones((hours, n_sym), bool)
    entry = np.full((hours, n_sym), 100.0)
    exit_raw = np.full((hours, n_sym), 100.0)
    returns = np.array([-0.06, -0.05, -0.04, 0.0, 0.01, 0.02, 0.03, 0.10])
    exit_raw[:, :] = 100 * (1 + returns)
    pred = np.full((hours, n_sym), np.nan)
    pred[:, :] = np.tile(np.linspace(-1, 1, n_sym), (hours, 1))
    funding = np.full((hours, n_sym), 0.001)
    cost = np.full((hours, n_sym), 0.0008)
    return {
        "symbols": [f"S{i}USDT" for i in range(n_sym)],
        "allowed": allowed,
        "entry": entry,
        "exit_raw": exit_raw,
        "last_close": np.full((hours, n_sym), 100.0),
        "funding": funding,
        "cost": cost,
    }, pred


def test_trade_slots_ranks_and_charges_costs_and_funding():
    ds, pred = make_mini_ds()
    trades = d.trade_slots(ds, pred, 0)
    slot0 = trades[trades["hour"] == 0]
    assert len(slot0) == 6
    assert set(slot0["sym"][slot0["side"] == 1]) == {5, 6, 7}
    assert set(slot0["sym"][slot0["side"] == -1]) == {0, 1, 2}
    for row in slot0:
        side = int(row["side"])
        gross = side * (ds["exit_raw"][0, row["sym"]] / 100.0 - 1)
        assert row["gross"] == pytest.approx(gross)
        assert row["net"] == pytest.approx(gross - side * 0.001 - 2 * 0.0008)
    expected = 0.05 - 2 * 0.0008  # funding cancels: 3 long, 3 short
    assert slot0["net"].mean() == pytest.approx(expected)


def test_trade_slots_one_leg_picks_the_extremes():
    ds, pred = make_mini_ds()
    trades = d.trade_slots(ds, pred, 0, legs=1)
    slot0 = trades[trades["hour"] == 0]
    assert len(slot0) == 2
    assert int(slot0[slot0["side"] == 1][0]["sym"]) == 7
    assert int(slot0[slot0["side"] == -1][0]["sym"]) == 0
    row = slot0[slot0["side"] == 1][0]
    assert row["net"] == pytest.approx(0.10 - 0.001 - 2 * 0.0008)


def test_random_control_one_leg_on_flat_prices():
    ds, _ = make_mini_ds()
    ds["exit_raw"][:] = 100.0
    trades = np.zeros(17, dtype=[("hour", "i4")])
    trades["hour"] = np.arange(17)
    control = d.random_control(ds, trades, draws=25, legs=1)
    # one long and one short: funding cancels and only the round-trip cost remains
    assert control == pytest.approx(np.full(25, -2 * 0.0008))


def test_forced_exit_and_missing_entry():
    ds, pred = make_mini_ds()
    ds["exit_raw"][0, 7] = np.nan
    ds["last_close"][0, 7] = 100.0
    ds["entry"][0, 6] = np.nan
    trades = d.trade_slots(ds, pred, 0)
    slot0 = trades[trades["hour"] == 0]
    assert 6 not in set(slot0["sym"])  # missing entry is skipped
    row = slot0[slot0["sym"] == 7][0]
    assert bool(row["forced"])
    assert row["gross"] == pytest.approx(1 * (99.0 / 100.0 - 1))


def test_training_embargo_drops_labels_ending_after_cut(monkeypatch):
    hours, n_sym = 20, 2
    x = np.zeros((hours, n_sym, len(d.NAMES)), np.float32)
    x[:, :, d.OWN_NAMES.index("ret_12")] = 1.0
    x[:, :, d.OWN_NAMES.index("vol_288")] = 1.0
    target = np.tile(np.arange(hours, dtype=np.float32)[:, None], (1, n_sym))
    ds = {
        "X": x,
        "target": target,
        "allowed": np.ones((hours, n_sym), bool),
        "entry": np.ones((hours, n_sym)),
    }
    captured = {}

    class FakeModel:
        def __init__(self, **kwargs):
            self.kwargs = kwargs

        def fit(self, x, y):
            captured["y"] = y.copy()
            return self

    monkeypatch.setattr(d.lgb, "LGBMRegressor", FakeModel)
    d.fit_model(ds, train_end_hour=12)
    # h + 8 <= 12 -> h = 0..4; both symbols
    assert sorted(captured["y"].tolist()) == [0, 0, 1, 1, 2, 2, 3, 3, 4, 4]
    # NaN labels are dropped
    target[3, 0] = np.nan
    d.fit_model(ds, train_end_hour=12)
    assert len(captured["y"]) == 9
    assert int((captured["y"] == 3).sum()) == 1  # only the second symbol at h=3 survives


def make_trades(hours: np.ndarray, value: float):
    n = len(hours)
    arr = np.zeros(n, dtype=[("hour", "i4"), ("sym", "i4"), ("side", "i1"), ("gross", "f8"),
                             ("funding", "f8"), ("cost", "f8"), ("net", "f8"), ("pred", "f8"),
                             ("forced", "?")])
    arr["hour"] = hours
    arr["sym"] = np.arange(n) % 30
    arr["side"] = 1
    arr["gross"] = value + 0.003
    arr["funding"] = 0.0
    arr["cost"] = 0.0
    arr["net"] = value
    return arr


def test_evaluate_pass_mark_and_weekly_bootstrap():
    slots = np.arange(4344, 17512, 8)  # 1646 slots, 16 per week
    hours = np.repeat(slots, 6)
    good = make_trades(hours, 0.0008)  # +8 bps per trade
    res = d.evaluate({}, good, np.full(1000, -0.001))
    assert res["trades"] == len(good)
    assert res["weeks"] >= 60
    assert res["ci_lo_bps"] > 0
    assert res["passed"] is True
    bad = good.copy()
    bad["net"] = -0.0008
    res = d.evaluate({}, bad, np.full(1000, 0.0))
    assert res["passed"] is False and not res["pass_ci"]
    # one huge week cannot carry the interval: the lower bound stays below zero
    mixed = make_trades(hours, -0.0005)
    mixed["net"][: len(hours) // 79] = 0.05  # one of the 79 weeks
    res = d.evaluate({}, mixed, np.full(1000, 0.0))
    assert res["mean_net_bps"] > 0
    assert res["ci_lo_bps"] < 0
    # trimming removes the best 1%
    trimmed = make_trades(hours, -0.0002)
    trimmed["net"][:20] = 1.0
    res = d.evaluate({}, trimmed, np.full(1000, 0.0))
    assert not res["pass_trimmed"]
