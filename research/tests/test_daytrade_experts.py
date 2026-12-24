"""Checks for the pre-registered optimization variants (no local data needed)."""

from __future__ import annotations

import numpy as np
import pytest

import daytrade_experts as e
import daytrade_futures as d


def make_ds(hours: int, syms: int, cost: np.ndarray | None = None) -> dict:
    x = np.zeros((hours, syms, len(d.NAMES)), np.float32)
    x[:, :, d.OWN_NAMES.index("ret_12")] = 1.0
    x[:, :, d.OWN_NAMES.index("vol_288")] = 1.0
    return {
        "X": x,
        "names": d.NAMES,
        "allowed": np.ones((hours, syms), bool),
        "entry": np.ones((hours, syms)),
        "target": np.zeros((hours, syms)),
        "cost": np.full((hours, syms), 0.0008) if cost is None else cost,
        "symbols": [f"S{i}USDT" for i in range(syms)],
    }


def set_market(ds: dict, ret: np.ndarray, vol: np.ndarray) -> None:
    ds["X"][:, :, d.NAMES.index("mean_ret_288")] = np.asarray(ret)[:, None]
    ds["X"][:, :, d.NAMES.index("mean_vol_288")] = np.asarray(vol)[:, None]


def test_regime_bits_sign_and_vol_median():
    ds = make_ds(4, 2)
    set_market(ds, [-0.01, 0.01, 0.0, np.nan], [0.02, 0.01, 0.03, np.nan])
    # up = return >= 0 (missing counts as zero); high = vol >= median (missing -> median)
    assert e.regime_bits(ds, median_vol=0.015).tolist() == [1, 2, 3, 3]
    assert e.regime_bits(ds).tolist() == [1, 2, 3, 3]
    assert e.regime_bits(ds, 1, 3, 0.015).tolist() == [2, 3]


class FakeModel:
    def __init__(self, value: float):
        self.value = value

    def predict(self, x):
        return np.full(len(x), self.value)


def test_moe_regime_routes_each_hour(monkeypatch):
    ds = make_ds(8, 2)
    set_market(
        ds,
        [-0.01, 0.01, -0.01, 0.01] * 2,
        [0.01, 0.01, 0.03, 0.03] * 2,
    )
    calls = []

    def fake_train(ds_, mask, params):
        assert params == e.BASE
        calls.append(int(mask.sum()))
        return FakeModel(10.0 + len(calls) - 1)

    monkeypatch.setattr(e, "train_l2", fake_train)
    out = e.predict_moe_regime(ds, np.ones((8, 2), bool), 0, 8)
    assert len(calls) == 4 and all(c > 0 for c in calls)
    # regimes per hour: 0, 2, 1, 3 repeated
    for h, value in enumerate([10.0, 12.0, 11.0, 13.0] * 2):
        assert np.allclose(out[h], value)


def test_moe_tier_routes_cheap_and_dear_coins(monkeypatch):
    cost = np.array(
        [
            [0.0008, 0.0008],
            [0.0011, 0.0011],
            [0.0008, 0.0011],
            [0.0011, 0.0008],
        ]
    )
    ds = make_ds(4, 2, cost)
    calls = []

    def fake_train(ds_, mask, params):
        calls.append(int(mask.sum()))
        return FakeModel(100.0 + len(calls) - 1)

    monkeypatch.setattr(e, "train_l2", fake_train)
    out = e.predict_moe_tier(ds, np.ones((4, 2), bool), 0, 4)
    assert len(calls) == 2
    expected = np.array(
        [
            [100.0, 100.0],
            [101.0, 101.0],
            [100.0, 101.0],
            [101.0, 100.0],
        ]
    )
    np.testing.assert_allclose(out, expected)


def test_rank_objective_labels_quintiles_per_hour(monkeypatch):
    ds = make_ds(2, 7)
    ds["target"][0] = np.linspace(0.01, 0.07, 7)
    ds["target"][1, :6] = np.linspace(0.01, 0.06, 6)
    mask = np.ones((2, 7), bool)
    mask[1, 6] = False
    captured = {}

    class FakeRanker:
        def __init__(self, **kwargs):
            captured["params"] = kwargs

        def fit(self, x, y, group):
            captured["group"] = list(group)
            captured["y"] = y.copy()
            return self

        def predict(self, x):
            return np.zeros(len(x))

    monkeypatch.setattr(e.lgb, "LGBMRanker", FakeRanker)
    pred = e.predict_rank(ds, mask, 0, 2)
    assert captured["params"]["objective"] == "lambdarank"
    assert captured["group"] == [7, 6]
    # 7 ascending targets -> 0,0,1,2,2,3,4; 6 ascending -> 0,0,1,2,3,4
    assert captured["y"].tolist() == [0, 0, 1, 2, 2, 3, 4, 0, 0, 1, 2, 3, 4]
    assert pred.shape == (2, 7)
    assert np.allclose(pred, 0.0)


def test_week_index_starts_on_monday():
    hours = np.array([48, 48 + 24 * 6, 48 + 24 * 7, 48 + 24 * 7 + 167])
    idx, n_week = e.week_index(hours)
    assert idx[0] == idx[1] != idx[2] == idx[3]
    assert n_week == 2


def test_block_means_constant_net_has_point_interval():
    hours = np.arange(0, 7 * 24 * 20, 8)
    week, n_week = e.week_index(hours)
    mean, lo, hi = e.block_means(np.full(len(hours), 0.0005), week, n_week, 0.025)
    assert mean == pytest.approx(0.0005)
    assert lo == pytest.approx(0.0005)
    assert hi == pytest.approx(0.0005)
