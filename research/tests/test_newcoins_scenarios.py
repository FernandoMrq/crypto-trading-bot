"""Synthetic offline tests for the scenario evaluation."""

from __future__ import annotations

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq

import newcoins_scenarios as ns


def test_first_per_pair_keeps_the_earliest_firing_row():
    pairs = np.array(["a", "b", "a", "b", "a"])
    mask = np.array([False, True, True, True, True])
    assert ns.first_per_pair(mask, pairs).tolist() == [1, 2]


def test_only_sent_buys_are_attempts():
    classes = np.array(["win", "no_fill", "no_fill", "unknown", "unsellable"])
    net = np.array([0.001, 0.0, -0.0003, 0.0, -0.0103])
    assert ns.attempted_rows(classes, net).tolist() == [True, False, True, False, True]


def test_scorable_refuses_missing_required_and_out_of_range():
    card = {
        "required_features": ["a"],
        "input_range": {"a": [0.0, 10.0], "b": [5.0, 5.0], "c": None},
        "range_margin": 0.1,
    }
    x = np.array(
        [[11.0, 5.5, 99.0], [11.5, 5.0, 0.0], [np.nan, 5.0, 0.0], [1.0, np.nan, np.nan]],
        dtype=np.float32,
    )
    assert ns.scorable(x, ["a", "b", "c"], card).tolist() == [True, False, False, True]


def test_summary_is_seeded_and_flags_small_samples():
    days = np.repeat(np.array([f"2026-12-0{d}" for d in range(1, 7)]), 10)
    net = np.random.default_rng(1).normal(size=len(days))
    first = ns.summarize(net, days)
    assert first == ns.summarize(net, days)
    assert first["mean_ci"][0] < first["mean"] < first["mean_ci"][1]
    assert not first["insufficient"]
    assert ns.summarize(net[:10], days[:10])["insufficient"]
    # One day: the interval resamples pairs; one trade has no interval at all.
    assert ns.summarize(net[:10], days[:10])["mean_ci"] is not None
    assert ns.summarize(net[:1], days[:1])["mean_ci"] is None
    assert ns.summarize(net[:0], days[:0])["mean"] is None


def test_extra_slippage_only_changes_completed_round_trips():
    classes = np.array(["win", "unsellable"])
    out = ns.extra_slippage(classes, np.array([0.002, -0.0103]), 0.05)
    assert np.isclose(out[0], 0.002 - 0.012 * (1 - 0.95**2))
    assert out[1] == -0.0103


def test_trailing_day_uses_only_bars_known_at_the_instant():
    n = 1_600
    open_ms = np.arange(n, dtype=np.int64) * ns.MINUTE
    available = open_ms + ns.MINUTE
    close = np.full(n, 100.0)
    close[1_500:] = 200.0
    before = available[1_500] - 1
    ret, vol = ns.trailing_day(open_ms, available, close, np.array([before, available[1_500]]))
    assert ret.tolist() == [0.0, 1.0]
    assert vol[0] == 0.0 < vol[1]
    assert np.isnan(ns.trailing_day(open_ms, available, close, np.array([ns.DAY]))[0][0])


def test_sells_are_counted_by_token_side_and_decision_time(tmp_path):
    one, zero = (1).to_bytes(16, "big"), bytes(16)
    amount = pa.binary(16)

    def write(table: str, data: pa.Table) -> None:
        (tmp_path / table / "2026-12-01").mkdir(parents=True)
        pq.write_table(data, tmp_path / table / "2026-12-01" / "part-0.parquet")

    write("pairs", pa.table({"pair": ["p", "q"], "token0": ["tok", ns.WBNB]}))
    # p sells token0; q sells token1. Rows: two sells and a buy of p, one sell of q.
    swaps = [
        ("p", one, zero, zero, one, 10),
        ("p", zero, one, one, zero, 11),
        ("p", one, zero, zero, one, 20),
        ("q", zero, one, one, zero, 12),
    ]
    columns = list(zip(*swaps, strict=True))
    write(
        "pair_events",
        pa.table(
            {
                "pair": columns[0],
                "kind": ["swap"] * len(swaps),
                "amount0_in": pa.array(columns[1], amount),
                "amount1_in": pa.array(columns[2], amount),
                "amount0_out": pa.array(columns[3], amount),
                "amount1_out": pa.array(columns[4], amount),
                "available_at_ms": columns[5],
            }
        ),
    )
    pairs = np.array(["p", "p", "q", "r"])
    counts = ns.sells_before(tmp_path, pairs, np.array([15, 20, 20, 20]))
    assert counts.tolist() == [1, 2, 1, 0]


def test_repeat_operator_flags_shared_openings_and_serial_sellers():
    facts = {f"s{i}": {"opening": 6.17, "sellers": set()} for i in range(ns.SERIAL)}
    facts |= {f"w{i}": {"opening": float(i), "sellers": {"op"}} for i in range(ns.SERIAL)}
    facts["alone"] = {"opening": 3.0, "sellers": {"x"}}
    facts["dry"] = {"opening": None, "sellers": set()}
    pairs = np.array(list(facts))
    assert pairs[~ns.repeat_operator(pairs, facts)].tolist() == ["alone", "dry"]
