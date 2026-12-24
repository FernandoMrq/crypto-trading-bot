"""Synthetic checks for futures order-flow and book features (no live data)."""

from __future__ import annotations

import math

import numpy as np
import pytest

import futures_features as ff


def depth_payload(
    bids,
    asks,
    *,
    symbol: str = "BTCUSDT",
    update_id: int = 100,
    event_ms: int = 1_000,
):
    return {
        "e": "depthUpdate",
        "E": event_ms,
        "T": event_ms,
        "s": symbol,
        "ps": symbol,
        "U": update_id,
        "u": update_id,
        "pu": update_id - 1,
        "b": [[str(price), str(qty)] for price, qty in bids],
        "a": [[str(price), str(qty)] for price, qty in asks],
        "st": 1,
    }


def agg_payload(
    price: float,
    qty: float,
    maker: bool,
    *,
    symbol: str = "BTCUSDT",
    event_ms: int = 1_000,
):
    return {
        "e": "aggTrade",
        "E": event_ms,
        "a": 1,
        "s": symbol,
        "p": str(price),
        "q": str(qty),
        "nq": str(qty),
        "f": 1,
        "l": 1,
        "T": event_ms,
        "m": maker,
        "st": 1,
    }


def mark_payload(
    mark: float = 101.0,
    *,
    funding: float = 0.0001,
    next_funding: int = 1_798_156_800_000,
    index: float = 100.2,
    symbol: str = "BTCUSDT",
    event_ms: int = 1_000,
):
    return {
        "e": "markPriceUpdate",
        "E": event_ms,
        "s": symbol,
        "p": str(mark),
        "ap": str(mark),
        "P": str(mark),
        "i": str(index),
        "r": str(funding),
        "T": next_funding,
        "st": 1,
    }


def liq_payload(
    side: str = "SELL",
    qty: float = 2.0,
    avg_price: float = 100.0,
    *,
    symbol: str = "BTCUSDT",
    price: float | None = None,
    event_ms: int = 1_000,
):
    fill_price = price if price is not None else avg_price
    return {
        "e": "forceOrder",
        "E": event_ms,
        "o": {
            "s": symbol,
            "S": side,
            "o": "LIMIT",
            "f": "IOC",
            "q": str(qty),
            "p": str(fill_price),
            "ap": str(avg_price),
            "X": "FILLED",
            "l": str(qty),
            "z": str(qty),
            "T": event_ms,
            "ps": symbol,
            "st": 1,
        },
    }


def generous_ages() -> dict[str, int]:
    return {stream: 10_000 for stream in ff.STREAMS}


def test_book_state_replaces_snapshot_sorts_dedupes_and_caps():
    book = ff.BookState()
    first = depth_payload(
        bids=[("99", "2"), ("100", "1"), ("98", "0"), ("100", "3")],
        asks=[("102", "1"), ("101", "2")],
        update_id=42,
    )
    book.apply(first)
    assert book.bids == [(100.0, 3.0), (99.0, 2.0)]
    assert book.asks == [(101.0, 2.0), (102.0, 1.0)]
    assert book.last_update_id == 42
    assert book.updates == 1

    second = depth_payload(
        bids=[("98", "5")],
        asks=[("103", "1"), ("102", "4")],
        update_id=43,
    )
    book.apply(second)
    assert book.bids == [(98.0, 5.0)]
    assert book.asks == [(102.0, 4.0), (103.0, 1.0)]
    assert book.updates == 2
    assert book.last_update_id == 43

    many_bids = [(str(100 - offset), "1") for offset in range(12)]
    many_asks = [(str(101 + offset), "1") for offset in range(12)]
    capped = ff.BookState()
    capped.apply(depth_payload(many_bids, many_asks))
    assert len(capped.bids) == 10
    assert capped.bids[0] == (100.0, 1.0)
    assert capped.bids[-1] == (91.0, 1.0)
    assert len(capped.asks) == 10
    assert capped.asks[0] == (101.0, 1.0)
    assert capped.asks[-1] == (110.0, 1.0)

    with pytest.raises(ValueError):
        ff.BookState().apply({"b": [["100", "1"]]})
    with pytest.raises(ValueError):
        ff.BookState().apply(depth_payload([("100", "-1")], [("101", "1")]))


def test_book_math_mid_spread_microprice_and_invalid_books():
    book = ff.BookState()
    book.apply(depth_payload([("100", "2")], [("101", "1")]))
    assert book.valid
    assert book.best_bid == (100.0, 2.0)
    assert book.best_ask == (101.0, 1.0)
    assert book.mid_price() == pytest.approx(100.5)
    assert book.spread_bps() == pytest.approx(1.0 / 100.5 * 10_000.0)
    assert book.microprice() == pytest.approx((100.0 * 1.0 + 101.0 * 2.0) / 3.0)

    empty = ff.BookState()
    assert not empty.valid
    assert math.isnan(empty.mid_price())
    assert math.isnan(empty.spread_bps())
    assert math.isnan(empty.microprice())
    for value in ff.book_feature_values(empty).values():
        assert math.isnan(value)

    crossed = ff.BookState()
    crossed.apply(depth_payload([("101", "1")], [("100", "1")]))
    assert not crossed.valid
    assert math.isnan(crossed.mid_price())
    assert math.isnan(crossed.spread_bps())
    assert math.isnan(crossed.microprice())

    one_sided = ff.BookState()
    one_sided.apply(depth_payload([("100", "1")], []))
    assert not one_sided.valid
    assert math.isnan(one_sided.mid_price())


def test_book_imbalance_math_top5_top10_and_depth_weighted():
    bids = [(str(100 - offset), "1") for offset in range(10)]
    asks = [(str(101 + offset), "1") for offset in range(10)]
    book = ff.BookState()
    book.apply(depth_payload(bids, asks))

    bid5 = sum(100 - offset for offset in range(5))
    ask5 = sum(101 + offset for offset in range(5))
    expected_5 = (bid5 - ask5) / (bid5 + ask5)
    bid10 = sum(100 - offset for offset in range(10))
    ask10 = sum(101 + offset for offset in range(10))
    expected_10 = (bid10 - ask10) / (bid10 + ask10)
    bid_w = sum((100 - offset) / (offset + 1) for offset in range(10))
    ask_w = sum((101 + offset) / (offset + 1) for offset in range(10))
    expected_weighted = (bid_w - ask_w) / (bid_w + ask_w)

    assert book.notional_imbalance(5) == pytest.approx(expected_5)
    assert book.notional_imbalance(10) == pytest.approx(expected_10)
    assert book.depth_weighted_imbalance() == pytest.approx(expected_weighted)

    features = ff.book_feature_values(book)
    assert features["book_imb_5"] == pytest.approx(expected_5)
    assert features["book_imb_10"] == pytest.approx(expected_10)
    assert features["book_depth_weighted_imb"] == pytest.approx(expected_weighted)
    assert features["mid_price"] == pytest.approx(100.5)
    assert features["spread_bps"] == pytest.approx(1.0 / 100.5 * 10_000.0)
    assert features["microprice"] == pytest.approx((100.0 * 1.0 + 101.0 * 1.0) / 2.0)

    with pytest.raises(ValueError):
        book.notional_imbalance(0)
    with pytest.raises(ValueError):
        book.depth_weighted_imbalance(0)


def test_agg_trade_m_semantics_and_parse():
    aggressive_buy = ff.parse_agg_trade(agg_payload(100.0, 2.0, maker=False))
    assert aggressive_buy.event_ms == 1_000
    assert aggressive_buy.symbol == "BTCUSDT"
    assert aggressive_buy.price == 100.0
    assert aggressive_buy.quantity == 2.0
    assert aggressive_buy.notional == 200.0
    assert aggressive_buy.is_buyer_maker is False
    assert aggressive_buy.taker_buy is True

    aggressive_sell = ff.parse_agg_trade(agg_payload(101.0, 1.0, maker=True))
    assert aggressive_sell.is_buyer_maker is True
    assert aggressive_sell.taker_buy is False
    assert aggressive_sell.notional == 101.0

    with pytest.raises(ValueError):
        ff.parse_agg_trade(agg_payload(100.0, 2.0, maker=False) | {"m": "false"})
    with pytest.raises(ValueError):
        ff.parse_agg_trade({"e": "aggTrade", "s": "BTCUSDT", "q": "1", "m": False})


def test_trade_window_features_and_boundaries():
    table = ff.build_feature_table(
        [1_000, 1_100],
        "BTCUSDT",
        agg_trades=[
            (900, agg_payload(50.0, 5.0, False)),  # excluded at t=1000: 900 <= 1000-100
            (950, agg_payload(100.0, 2.0, False)),  # taker buy
            (1_000, agg_payload(101.0, 1.0, True)),  # taker sell, exact grid time
            (1_001, agg_payload(110.0, 2.0, False)),  # future at t=1000, only in t=1100
        ],
        trade_window_ms=100,
        max_age_ms={"agg_trades": 1_000},
    )
    count = table.column("trade_count")
    buy_qty = table.column("trade_buy_qty")
    sell_qty = table.column("trade_sell_qty")
    buy_notional = table.column("trade_buy_notional")
    sell_notional = table.column("trade_sell_notional")
    imbalance = table.column("trade_imbalance")
    vwap = table.column("trade_vwap")

    assert count.tolist() == [2.0, 1.0]
    assert buy_qty[0] == pytest.approx(2.0)
    assert sell_qty[0] == pytest.approx(1.0)
    assert buy_notional[0] == pytest.approx(200.0)
    assert sell_notional[0] == pytest.approx(101.0)
    assert imbalance[0] == pytest.approx((200.0 - 101.0) / 301.0)
    assert vwap[0] == pytest.approx(301.0 / 3.0)

    assert buy_qty[1] == pytest.approx(2.0)
    assert sell_qty[1] == pytest.approx(0.0)
    assert buy_notional[1] == pytest.approx(220.0)
    assert sell_notional[1] == pytest.approx(0.0)
    assert imbalance[1] == pytest.approx(1.0)
    assert vwap[1] == pytest.approx(110.0)


def test_mark_price_funding_and_basis():
    parsed = ff.parse_mark_price(
        mark_payload(101.0, funding=0.0001, next_funding=1_798_156_800_000)
    )
    assert parsed.event_ms == 1_000
    assert parsed.symbol == "BTCUSDT"
    assert parsed.mark_price == 101.0
    assert parsed.index_price == pytest.approx(100.2)
    assert parsed.funding_rate == 0.0001
    assert parsed.next_funding_ms == 1_798_156_800_000

    table = ff.build_feature_table(
        [1_000],
        "BTCUSDT",
        depth=[(1_000, depth_payload([("99.5", "1")], [("100.5", "1")]))],
        mark_price=[(1_000, mark_payload(101.0, funding=0.0001, next_funding=1_798_156_800_000))],
    )
    assert table.column("mid_price")[0] == pytest.approx(100.0)
    assert table.column("mark_price")[0] == pytest.approx(101.0)
    assert table.column("mark_basis_bps")[0] == pytest.approx(100.0)
    assert table.column("funding_rate")[0] == pytest.approx(0.0001)
    assert table.column("next_funding_ms")[0] == 1_798_156_800_000

    missing_funding = ff.parse_mark_price({"e": "markPriceUpdate", "s": "BTCUSDT", "p": "101"})
    assert missing_funding.mark_price == 101.0
    assert math.isnan(missing_funding.funding_rate)
    assert math.isnan(missing_funding.next_funding_ms)


def test_liquidation_filter_window_and_parse_fallbacks():
    table = ff.build_feature_table(
        [1_000, 1_050, 1_100],
        "BTCUSDT",
        liquidations=[
            (900, liq_payload("SELL", 5.0, 10.0)),  # excluded by window boundary
            (950, liq_payload("SELL", 2.0, 100.0)),  # 200 sell notional
            (950, liq_payload("BUY", 1.0, 10.0, symbol="ETHUSDT")),  # other symbol
            (1_001, liq_payload("BUY", 1.5, 101.0)),  # 151.5 buy notional
        ],
        liquidation_window_ms=100,
        max_age_ms={"liquidations": 1_000},
    )
    buy = table.column("liq_buy_notional")
    sell = table.column("liq_sell_notional")
    imbalance = table.column("liq_imbalance")

    assert buy[0] == pytest.approx(0.0)
    assert sell[0] == pytest.approx(200.0)
    assert imbalance[0] == pytest.approx(-1.0)
    assert buy[1] == pytest.approx(151.5)
    assert sell[1] == pytest.approx(0.0)
    assert imbalance[1] == pytest.approx(1.0)
    assert buy[2] == pytest.approx(151.5)
    assert sell[2] == pytest.approx(0.0)
    assert table.column("liquidations_age_ms").tolist() == [50.0, 49.0, 99.0]
    assert table.column("liquidations_stale").tolist() == [0.0, 0.0, 0.0]

    empty = ff.build_feature_table(
        [1_000],
        "BTCUSDT",
        liquidations=[(990, liq_payload("SELL", 2.0, 100.0))],
        liquidation_window_ms=10,
        max_age_ms={"liquidations": 100},
    )
    assert empty.column("liquidations_stale")[0] == 0.0
    assert empty.column("liq_buy_notional")[0] == 0.0
    assert empty.column("liq_sell_notional")[0] == 0.0
    assert math.isnan(empty.column("liq_imbalance")[0])

    order = {
        "s": "BTCUSDT",
        "S": "BUY",
        "q": "9",
        "p": "50",
        "ap": "0",
        "l": "3",
    }
    parsed = ff.parse_liquidation({"e": "forceOrder", "E": 5, "o": order})
    assert parsed.side == "BUY"
    assert parsed.quantity == 3.0
    assert parsed.price == 50.0
    assert parsed.notional == 150.0
    assert parsed.event_ms == 5

    cumulative = dict(order, z="7", l="1", ap="20")
    parsed_cumulative = ff.parse_liquidation({"e": "forceOrder", "E": 6, "o": cumulative})
    assert parsed_cumulative.quantity == 7.0
    assert parsed_cumulative.price == 20.0
    assert parsed_cumulative.notional == 140.0

    with pytest.raises(ValueError):
        ff.parse_liquidation({"e": "forceOrder", "E": 5, "o": dict(order, S="HOLD")})
    with pytest.raises(ValueError):
        ff.parse_liquidation({"e": "forceOrder", "E": 5, "breaks": {}})


def test_no_lookahead_before_exact_and_after_grid():
    depth_records = [
        (1_000, depth_payload([("100", "1")], [("101", "1")])),
        (1_001, depth_payload([("200", "1")], [("201", "1")])),
    ]
    trade_records = [
        (1_000, agg_payload(10.0, 1.0, False)),
        (1_001, agg_payload(20.0, 1.0, True)),
    ]
    mark_records = [(1_000, mark_payload(101.0)), (1_001, mark_payload(102.0))]
    liq_records = [
        (1_000, liq_payload("SELL", 5.0, 10.0)),
        (1_001, liq_payload("BUY", 7.0, 10.0)),
    ]
    kwargs = {
        "depth": depth_records,
        "agg_trades": trade_records,
        "mark_price": mark_records,
        "liquidations": liq_records,
        "trade_window_ms": 1_000,
        "liquidation_window_ms": 1_000,
        "max_age_ms": generous_ages(),
    }

    table = ff.build_feature_table([999, 1_000], "BTCUSDT", **kwargs)
    for name in (
        "mid_price",
        "spread_bps",
        "microprice",
        "book_imb_5",
        "trade_count",
        "mark_price",
        "liq_buy_notional",
    ):
        assert math.isnan(table.column(name)[0])
    for stream in ff.STREAMS:
        assert math.isnan(table.column(f"{stream}_age_ms")[0])
        assert table.column(f"{stream}_stale")[0] == 1.0

    row = 1
    assert table.column("mid_price")[row] == pytest.approx(100.5)
    assert table.column("mark_price")[row] == pytest.approx(101.0)
    assert table.column("trade_buy_qty")[row] == pytest.approx(1.0)
    assert table.column("trade_sell_qty")[row] == pytest.approx(0.0)
    assert table.column("trade_count")[row] == pytest.approx(1.0)
    assert table.column("liq_sell_notional")[row] == pytest.approx(50.0)
    assert table.column("liq_buy_notional")[row] == pytest.approx(0.0)
    for stream in ff.STREAMS:
        assert table.column(f"{stream}_age_ms")[row] == 0.0
        assert table.column(f"{stream}_stale")[row] == 0.0

    later = ff.build_feature_table([1_001], "BTCUSDT", **kwargs)
    assert later.column("mid_price")[0] == pytest.approx(200.5)
    assert later.column("mark_price")[0] == pytest.approx(102.0)
    assert later.column("trade_buy_qty")[0] == pytest.approx(1.0)
    assert later.column("trade_sell_qty")[0] == pytest.approx(1.0)
    assert later.column("trade_count")[0] == pytest.approx(2.0)
    assert later.column("liq_buy_notional")[0] == pytest.approx(70.0)
    assert later.column("liq_sell_notional")[0] == pytest.approx(50.0)
    assert later.column("liq_imbalance")[0] == pytest.approx((70.0 - 50.0) / 120.0)


def test_stale_gap_nan_age_flags_and_recovery():
    table = ff.build_feature_table(
        [1_000, 1_099, 1_100, 1_101, 1_200, 1_300, 1_301],
        "BTCUSDT",
        depth=[
            (1_000, depth_payload([("100", "1")], [("101", "1")])),
            (1_200, depth_payload([("200", "1")], [("201", "1")])),
        ],
        agg_trades=[(800, agg_payload(10.0, 1.0, False))],
        mark_price=[(1_000, mark_payload(101.0, funding=0.0002))],
        trade_window_ms=100,
        max_age_ms={
            "depth": 100,
            "agg_trades": 500,
            "mark_price": 100,
            "liquidations": 100,
        },
    )
    mid = table.column("mid_price")
    depth_age = table.column("depth_age_ms")
    depth_stale = table.column("depth_stale")
    mark_price = table.column("mark_price")
    mark_basis = table.column("mark_basis_bps")
    mark_age = table.column("mark_price_age_ms")
    mark_stale = table.column("mark_price_stale")
    trade_count = table.column("trade_count")
    trade_vwap = table.column("trade_vwap")
    trade_age = table.column("agg_trades_age_ms")
    trade_stale = table.column("agg_trades_stale")

    assert mid[0] == pytest.approx(100.5)
    assert mid[1] == pytest.approx(100.5)
    assert mid[2] == pytest.approx(100.5)  # age == 100 is still fresh
    assert math.isnan(mid[3])  # age 101 > 100 -> stale -> NaN
    assert mid[4] == pytest.approx(200.5)  # recovery on new depth record
    assert mid[5] == pytest.approx(200.5)
    assert math.isnan(mid[6])
    assert depth_age.tolist() == [0.0, 99.0, 100.0, 101.0, 0.0, 100.0, 101.0]
    assert depth_stale.tolist() == [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0]

    assert mark_price[0] == pytest.approx(101.0)
    assert mark_basis[0] == pytest.approx((101.0 - 100.5) / 100.5 * 10_000.0)
    assert mark_price[2] == pytest.approx(101.0)
    assert math.isnan(mark_price[3])
    assert math.isnan(mark_basis[3])
    # At 1200 the mark feed is already stale even though depth was refreshed.
    assert math.isnan(mark_price[4])
    assert math.isnan(mark_basis[4])
    assert math.isnan(mark_price[5])
    assert mark_age.tolist() == [0.0, 99.0, 100.0, 101.0, 200.0, 300.0, 301.0]
    assert mark_stale.tolist() == [0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]

    # Fresh trade feed with an empty trailing window yields zero volumes, not stale carry.
    assert trade_count[0] == 0.0
    assert table.column("trade_buy_qty")[0] == 0.0
    assert table.column("trade_sell_qty")[0] == 0.0
    assert table.column("trade_buy_notional")[0] == 0.0
    assert math.isnan(table.column("trade_vwap")[0])
    assert math.isnan(table.column("trade_imbalance")[0])
    assert trade_age[0] == 200.0
    assert trade_stale[0] == 0.0
    assert trade_age[4] == 400.0
    assert trade_stale[4] == 0.0
    assert trade_age[5] == 500.0  # age == max age is still fresh
    assert trade_stale[5] == 0.0
    assert math.isnan(trade_count[6])  # age 501 > 500 -> stale -> NaN
    assert math.isnan(trade_vwap[6])
    assert trade_age[6] == 501.0
    assert trade_stale[6] == 1.0

    assert math.isnan(table.column("liquidations_age_ms")[0])
    assert table.column("liquidations_stale")[0] == 1.0
    assert math.isnan(table.column("liq_buy_notional")[0])
    assert math.isnan(table.column("liq_imbalance")[0])


def test_mixed_records_match_per_feed_and_columns_are_deterministic():
    depth = [(1_000, depth_payload([("100", "2")], [("101", "1")]))]
    trades = [
        (990, agg_payload(100.0, 1.0, False)),
        (1_000, agg_payload(101.0, 0.5, True)),
    ]
    marks = [(1_000, mark_payload(100.5, funding=0.0002))]
    liqs = [(950, liq_payload("BUY", 1.0, 100.0))]
    grid = ff.build_grid(1_000, 1_101, 50)
    assert grid.tolist() == [1_000, 1_050, 1_100]

    kwargs = {
        "depth": depth,
        "agg_trades": trades,
        "mark_price": marks,
        "liquidations": liqs,
        "trade_window_ms": 1_000,
        "liquidation_window_ms": 1_000,
        "max_age_ms": generous_ages(),
    }
    per_feed = ff.build_feature_table(grid, "BTCUSDT", **kwargs)

    stream_records = [ff.StreamRecord(recv, "depth", payload) for recv, payload in depth] + [
        ff.StreamRecord(recv, "agg_trades", payload) for recv, payload in trades
    ]
    stream_records += [ff.StreamRecord(recv, "mark_price", payload) for recv, payload in marks]
    stream_records += [ff.StreamRecord(recv, "liquidations", payload) for recv, payload in liqs]
    mixed_typed = list(reversed(stream_records))
    mixed_inferred = [(recv, payload) for recv, payload in (depth + trades + marks + liqs)]
    for records in (mixed_typed, mixed_inferred):
        mixed = ff.build_feature_table(
            grid,
            "BTCUSDT",
            records=records,
            **{
                "trade_window_ms": 1_000,
                "liquidation_window_ms": 1_000,
                "max_age_ms": generous_ages(),
            },
        )
        np.testing.assert_allclose(mixed.values, per_feed.values, equal_nan=True)
        assert mixed.names == per_feed.names == ff.FEATURE_NAMES
        assert mixed.values.shape == (3, len(ff.FEATURE_NAMES))
        assert mixed.times_ms.tolist() == [1_000, 1_050, 1_100]
        assert list(mixed.to_dict()) == list(ff.FEATURE_NAMES)
        assert mixed.column("mid_price").tolist() == per_feed.column("mid_price").tolist()

    assert ff.build_feature_table(grid, "BTCUSDT", **kwargs).values.tolist() == (
        per_feed.values.tolist()
    )

    # Other symbols are ignored, and event-shape helpers are exposed.
    other = ff.build_feature_table(
        [1_000],
        "BTCUSDT",
        depth=[(1_000, depth_payload([("1", "1")], [("2", "1")], symbol="ETHUSDT"))],
        max_age_ms=generous_ages(),
    )
    assert math.isnan(other.column("mid_price")[0])

    recv_ms, payload = ff.parse_jsonl_line(b'1000 {"e":"aggTrade","p":"1"}\n')
    assert recv_ms == 1_000
    assert payload == {"e": "aggTrade", "p": "1"}
    assert ff.infer_stream({"e": "depthUpdate"}) == "depth"
    assert ff.infer_stream({"e": "aggTrade"}) == "agg_trades"
    assert ff.infer_stream({"e": "markPriceUpdate"}) == "mark_price"
    assert ff.infer_stream({"e": "forceOrder"}) == "liquidations"
    assert ff.payload_symbol("depth", {"s": "btcusdt"}) == "BTCUSDT"
    assert ff.payload_symbol("liquidations", {"o": {"s": "ethusdt"}}) == "ETHUSDT"

    empty = ff.build_feature_table([], "BTCUSDT")
    assert empty.values.shape == (0, len(ff.FEATURE_NAMES))

    with pytest.raises(ValueError):
        ff.build_grid(0, 100, 0)
    with pytest.raises(ValueError):
        ff.build_grid(100, 0, 10)
    with pytest.raises(ValueError):
        ff.build_feature_table([1_000, 1_000], "BTCUSDT")
    with pytest.raises(ValueError):
        ff.build_feature_table([1_000], "BTCUSDT", max_age_ms={"unknown": 1})
    with pytest.raises(ValueError):
        ff.build_feature_table([1_000], "BTCUSDT", records=[(1_000, "bad", {})])
    with pytest.raises(ValueError):
        ff.infer_stream({"e": "bookTicker"})
    with pytest.raises(ValueError):
        ff.parse_jsonl_line("not-a-record")
