import numpy as np
import pytest

import daytrade as dt


def bars(n: int, seed: int) -> dict[str, np.ndarray]:
    rng = np.random.default_rng(seed)
    close = 100 * np.exp(np.cumsum(rng.normal(0, 1e-3, n)))
    opens = np.r_[100.0, close[:-1]]
    quote = rng.uniform(1e3, 1e4, n)
    return {
        "minute": np.arange(n),
        "open": opens,
        "high": np.maximum(opens, close) * 1.001,
        "low": np.minimum(opens, close) * 0.999,
        "close": close,
        "quote": quote,
        "trades": rng.integers(10, 1000, n).astype(float),
        "taker": quote * rng.uniform(0, 1, n),
    }


def change_from(source: dict, cut: int) -> dict:
    """The same bars with every value of bar ``cut`` and later replaced."""
    other = bars(len(source["minute"]), seed=99)
    return {k: np.r_[v[:cut], other[k][cut:] * (1 if k == "minute" else 3)]
            for k, v in source.items()}  # fmt: skip


def test_changing_future_bars_does_not_change_past_features_or_decisions():
    n, cut = 4000, 3000
    own, btc = bars(n, 1), bars(n, 2)
    names, before = dt.features(own, btc, 1)
    _, after = dt.features(change_from(own, cut), change_from(btc, cut), 1)
    # The decision at the open of bar ``cut`` may not see bar ``cut`` itself.
    np.testing.assert_array_equal(before[: cut + 1], after[: cut + 1])
    assert not np.array_equal(before[cut + 1 :], after[cut + 1 :])

    column = names.index("ret_15")
    for feature_set in (before, after):
        assert np.isfinite(feature_set[dt.DAY + 1 :, column]).all()
    decide = lambda x: dt.pick_entries(x[:, column] > 0.002, 15, 0, n)  # noqa: E731
    past = lambda entries: entries[entries <= cut]  # noqa: E731
    assert len(past(decide(before))) > 0
    np.testing.assert_array_equal(past(decide(before)), past(decide(after)))


def test_training_labels_end_an_embargo_before_validation():
    opens = bars(5000, 3)["open"]
    end, h = 4000, 60
    rows = dt.train_rows(len(opens), h, end)
    assert rows.max() + h <= end - dt.EMBARGO
    # Prices from the validation start on cannot reach any training label.
    changed = np.r_[opens[:end], opens[end:] * 2]
    np.testing.assert_array_equal(
        dt.forward_return(opens, h)[rows], dt.forward_return(changed, h)[rows]
    )


def test_cost_of_one_hand_computed_trade():
    # Buy at 100, sell at 101, 10 bps fee + 1 bp slippage per side:
    # paid 100 * 1.0011 = 100.11, received 101 * 0.9989 = 100.8889.
    expected = 100.8889 / 100.11 - 1
    assert dt.net_return(100.0, 101.0, 11.0) == pytest.approx(expected, abs=1e-12)
    trades = {"gross": np.array([0.01]), "i": np.array([0]), "h": 5}
    assert dt.net_of(trades, 10.0, 1.0)[0] == pytest.approx(expected, abs=1e-12)
    assert expected == pytest.approx(0.0077804, abs=1e-7)


def test_one_position_per_symbol_and_exit_inside_the_period():
    signal = np.ones(20, dtype=bool)
    np.testing.assert_array_equal(dt.pick_entries(signal, 5, 0, 17), [0, 5, 10])


def test_entry_is_the_next_second_open_and_delay_moves_it():
    seconds = np.arange(120)
    cols = {
        "open_time": (dt.BASE_MINUTE * 60 + seconds) * 1_000_000,
        "open": 100.0 + seconds,
        "high": 101.0 + seconds,
        "low": 99.0 + seconds,
        "close": 100.5 + seconds,
        "quote": np.ones(120),
        "trades": np.ones(120),
        "taker": np.ones(120),
    }
    out = dt.aggregate(cols, one_second=True)
    np.testing.assert_array_equal(out["minute"], [0, 1])
    np.testing.assert_array_equal(out["open"], [100.0, 160.0])
    np.testing.assert_array_equal(out["open_at"][1], 160.0 + np.arange(6))
    np.testing.assert_array_equal(out["close"], [159.5, 219.5])
    np.testing.assert_array_equal(out["quote"], [60.0, 60.0])

    # Second 60 has no trade: its open repeats the previous close and is not a fill price.
    cols["trades"][60] = 0
    out = dt.aggregate(cols, one_second=True)
    np.testing.assert_array_equal(out["open"], [100.0, 161.0])
    np.testing.assert_array_equal(out["open_at"][1][:3], [161.0, 161.0, 162.0])
    np.testing.assert_array_equal(out["low"], [99.0, 160.0])
