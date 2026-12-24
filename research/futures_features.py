"""Causally-aligned order-flow and book features from recorded futures streams.

Self-contained helpers for the public Binance USD-M futures recorder
(``.docs/research/daytrade-data.md``). Records come from the stored JSONL lines
``<local recv_ms> <compact JSON payload>``; payloads are the Binance ``data``
objects (combined-stream wrappers were already stripped by the recorder). The
functions here are pure or operate on an explicit in-memory state; they do no
file, network or clock access.

Verified payload schemas (read-only sample of the live 2026-12-24 recording):

* Depth (``<symbol>@depth10@100ms``): ``e:"depthUpdate"``, ``E`` event ms, ``T``
  transaction ms, ``s``/``ps`` symbol, ``U``/``u``/``pu`` update ids, ``b`` and
  ``a`` arrays of ``[price, qty]`` strings. Despite the ``depthUpdate`` event
  name and sequence ids, the partial-depth stream sends a **full replacement
  top-10 snapshot** on every message: in 200 consecutive live messages both
  sides always had exactly 10 levels, bids were descending, asks ascending, and
  no zero quantities appeared. The update ids jump (``U != previous u + 1``)
  because many book changes occur between 100 ms snapshots while
  ``pu == previous u``. ``BookState.apply`` therefore replaces both sides with
  the payload levels (sorted, zero quantities dropped, capped at 10 levels). It
  is not an incremental diff engine for raw ``@depth`` diff streams.
* Aggregated trades (``<symbol>@aggTrade``): ``e:"aggTrade"``, ``E`` event ms,
  ``a`` aggregate id, ``s`` symbol, ``p`` price, ``q`` base quantity, ``f``/``l``
  first/last trade ids, ``T`` trade ms, ``m`` bool. Binance defines ``m`` as
  "is the buyer the market maker?": ``m=False`` is a taker (aggressive) buy and
  ``m=True`` is a taker (aggressive) sell. Notional is computed as ``p * q``;
  the extra ``nq`` field is not used.
* Mark price (``<symbol>@markPrice@1s``): ``e:"markPriceUpdate"``, ``E`` event
  ms, ``s`` symbol, ``p`` mark price, ``i`` index price, ``P`` estimated settle
  price, ``ap`` alternate mark field, ``r`` funding rate as a decimal fraction
  per funding interval (``0.00010000`` is 1 bp), ``T`` next funding time in
  epoch ms.
* Liquidations (all-market ``!forceOrder@arr``, already filtered per symbol by
  the recorder): ``e:"forceOrder"``, ``E`` event ms, ``o`` object with ``s``
  symbol, ``S`` forced order side (``BUY``/``SELL``), ``q`` original quantity,
  ``p`` price, ``ap`` average fill price, ``z`` cumulative filled quantity,
  ``l`` last filled quantity, ``T`` trade ms. Liquidation notional uses
  cumulative filled quantity ``z`` (falling back to ``l``/``q``) times average
  fill price ``ap`` (falling back to ``p``). ``S="BUY"`` means the forced order
  bought (short liquidation); ``S="SELL"`` means it sold (long liquidation).

Alignment and units:

* The feature grid is an explicit strictly increasing UTC epoch-ms grid. A row
  at ``t`` incorporates exactly the records with ``recv_ms <= t``; records at
  ``t`` are included and records after ``t`` are not. Event timestamps
  (``E``/``T``) are parsed for metadata but alignment uses local ``recv_ms`` as
  required by the recorder protocol.
* Trailing windows are half-open ``(t - window_ms, t]`` on ``recv_ms``.
* If a feed has no record yet or its last record is older than the configured
  max age, its feature columns are NaN and its ``*_stale`` flag is 1. There is
  no backward fill that hides staleness. Age columns are milliseconds since the
  last record (NaN when the feed has never emitted).
* NaN is used for any unavailable or undefined value. When a feed is fresh but
  the trailing window is empty, volumes/notionals/counts are 0.0 while
  imbalance and VWAP are NaN (zero denominator).

Feature columns (deterministic order, all float64 in ``FeatureTable.values``):

Book (quote price or fraction, NaN if depth missing/stale/crossed/one-sided):
    mid_price, spread_bps, microprice, book_imb_5, book_imb_10,
    book_depth_weighted_imb

Order flow over ``trade_window_ms`` (base qty, quote notional, fraction):
    trade_count, trade_buy_qty, trade_sell_qty, trade_buy_notional,
    trade_sell_notional, trade_imbalance, trade_vwap

Mark/funding (quote price, bps, decimal fraction, epoch ms):
    mark_price, mark_basis_bps, funding_rate, next_funding_ms

Liquidations over ``liquidation_window_ms`` (quote notional, fraction):
    liq_buy_notional, liq_sell_notional, liq_imbalance

Feed ages and staleness flags (ms, 0/1):
    depth_age_ms, agg_trades_age_ms, mark_price_age_ms, liquidations_age_ms,
    depth_stale, agg_trades_stale, mark_price_stale, liquidations_stale

Formulas:

* ``spread_bps = (best_ask - best_bid) / mid * 10_000``.
* ``microprice = (best_bid * ask_qty + best_ask * bid_qty) / (bid_qty + ask_qty)``.
* Book notional imbalance for ``k`` levels:
  ``(sum_bid(p*q) - sum_ask(p*q)) / (sum_bid(p*q) + sum_ask(p*q))`` over the top
  ``k`` levels, which are quote-currency notional sums.
* ``book_depth_weighted_imb`` is the same notional imbalance over up to 10 levels
  with level weights ``1/(i+1)`` (``i=0`` is the best level): each level's
  notional is multiplied by its weight before differencing/summing.
* ``trade_imbalance = (buy_notional - sell_notional) /
  (buy_notional + sell_notional)``; ``trade_vwap = total_notional / total_qty``.
* ``mark_basis_bps = (mark_price - mid_price) / mid_price * 10_000``.
* ``liq_imbalance = (buy_notional - sell_notional) /
  (buy_notional + sell_notional)``.
"""

from __future__ import annotations

import json
import math
from collections import deque
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass, field
from typing import Any

import numpy as np

NaN = float("nan")

STREAMS: tuple[str, ...] = ("depth", "agg_trades", "mark_price", "liquidations")

#: Default max age (ms since last recv_ms) before a feed is considered stale.
DEFAULT_STALE_MS: dict[str, int] = {
    "depth": 500,
    "agg_trades": 5_000,
    "mark_price": 3_000,
    "liquidations": 300_000,
}

#: Deterministic column order of the feature table.
FEATURE_NAMES: tuple[str, ...] = (
    "mid_price",
    "spread_bps",
    "microprice",
    "book_imb_5",
    "book_imb_10",
    "book_depth_weighted_imb",
    "trade_count",
    "trade_buy_qty",
    "trade_sell_qty",
    "trade_buy_notional",
    "trade_sell_notional",
    "trade_imbalance",
    "trade_vwap",
    "mark_price",
    "mark_basis_bps",
    "funding_rate",
    "next_funding_ms",
    "liq_buy_notional",
    "liq_sell_notional",
    "liq_imbalance",
    "depth_age_ms",
    "agg_trades_age_ms",
    "mark_price_age_ms",
    "liquidations_age_ms",
    "depth_stale",
    "agg_trades_stale",
    "mark_price_stale",
    "liquidations_stale",
)

BOOK_FEATURES: tuple[str, ...] = FEATURE_NAMES[:6]


@dataclass(frozen=True)
class StreamRecord:
    """One stored stream record with its stream label (``STREAMS``)."""

    recv_ms: int
    stream: str
    payload: Mapping[str, Any]


@dataclass(frozen=True)
class AggTrade:
    """Parsed ``aggTrade`` payload."""

    event_ms: int
    symbol: str
    price: float
    quantity: float
    notional: float
    is_buyer_maker: bool
    taker_buy: bool


@dataclass(frozen=True)
class MarkPrice:
    """Parsed ``markPriceUpdate`` payload."""

    event_ms: int
    symbol: str
    mark_price: float
    index_price: float
    funding_rate: float
    next_funding_ms: float


@dataclass(frozen=True)
class Liquidation:
    """Parsed ``forceOrder`` payload (one forced order)."""

    event_ms: int
    symbol: str
    side: str
    quantity: float
    price: float
    notional: float


@dataclass(frozen=True)
class FeatureTable:
    """Fixed-grid feature matrix with explicit column names."""

    times_ms: np.ndarray
    names: tuple[str, ...]
    values: np.ndarray

    def column(self, name: str) -> np.ndarray:
        """Return the 1-D column named ``name``."""
        try:
            index = self.names.index(name)
        except ValueError:
            raise KeyError(name) from None
        return self.values[:, index]

    def to_dict(self) -> dict[str, np.ndarray]:
        """Return columns as an ordered mapping name -> 1-D array."""
        return {name: self.values[:, index] for index, name in enumerate(self.names)}


@dataclass
class BookState:
    """In-memory top-10 bid/ask book updated from recorded depth snapshots.

    Live ``@depth10@100ms`` payloads carry full replacement top-10 snapshots in
    ``b``/``a`` (see the module docstring for verification details). ``apply``
    replaces both sides rather than merging levels, then sorts bids descending
    and asks ascending and drops zero/duplicate price levels.
    """

    bids: list[tuple[float, float]] = field(default_factory=list)
    asks: list[tuple[float, float]] = field(default_factory=list)
    max_levels: int = 10
    last_update_id: int | None = None
    updates: int = 0

    def apply(self, payload: Mapping[str, Any]) -> None:
        """Replace the book from one depth payload's ``b``/``a`` levels."""
        raw_bids = payload.get("b", payload.get("bids"))
        raw_asks = payload.get("a", payload.get("asks"))
        if raw_bids is None or raw_asks is None:
            raise ValueError("depth payload must contain both 'b' and 'a' levels")
        self.bids = _parse_levels(raw_bids, descending=True)[: self.max_levels]
        self.asks = _parse_levels(raw_asks, descending=False)[: self.max_levels]
        update_id = payload.get("u", payload.get("lastUpdateId"))
        if update_id is not None:
            self.last_update_id = int(update_id)
        self.updates += 1

    @property
    def best_bid(self) -> tuple[float, float] | None:
        """Best bid ``(price, qty)`` or ``None``."""
        return self.bids[0] if self.bids else None

    @property
    def best_ask(self) -> tuple[float, float] | None:
        """Best ask ``(price, qty)`` or ``None``."""
        return self.asks[0] if self.asks else None

    @property
    def valid(self) -> bool:
        """Both sides exist, prices are positive and ask is above bid."""
        if not self.bids or not self.asks:
            return False
        bid, _ = self.bids[0]
        ask, _ = self.asks[0]
        return bid > 0 and ask > bid

    def mid_price(self) -> float:
        """Mid price in quote currency, NaN when the book is invalid."""
        if not self.valid:
            return NaN
        return 0.5 * (self.bids[0][0] + self.asks[0][0])

    def spread_bps(self) -> float:
        """Relative spread ``(ask - bid) / mid`` in basis points."""
        if not self.valid:
            return NaN
        bid, ask = self.bids[0][0], self.asks[0][0]
        mid = 0.5 * (bid + ask)
        return (ask - bid) / mid * 10_000.0

    def microprice(self) -> float:
        """Size-weighted best-level microprice (quote currency)."""
        if not self.valid:
            return NaN
        bid, bid_qty = self.bids[0]
        ask, ask_qty = self.asks[0]
        total_qty = bid_qty + ask_qty
        if total_qty <= 0:
            return NaN
        return (bid * ask_qty + ask * bid_qty) / total_qty

    def notional_imbalance(self, levels: int) -> float:
        """Top-``levels`` bid/ask notional imbalance in ``[-1, 1]`` or NaN."""
        if levels <= 0:
            raise ValueError("levels must be positive")
        bid_notional = sum(price * qty for price, qty in self.bids[:levels])
        ask_notional = sum(price * qty for price, qty in self.asks[:levels])
        total = bid_notional + ask_notional
        if total <= 0:
            return NaN
        return (bid_notional - ask_notional) / total

    def depth_weighted_imbalance(self, levels: int = 10) -> float:
        """Notional imbalance over up to ``levels`` levels weighted by ``1/(i+1)``."""
        if levels <= 0:
            raise ValueError("levels must be positive")
        bid_weighted = sum(
            price * qty / (index + 1) for index, (price, qty) in enumerate(self.bids[:levels])
        )
        ask_weighted = sum(
            price * qty / (index + 1) for index, (price, qty) in enumerate(self.asks[:levels])
        )
        total = bid_weighted + ask_weighted
        if total <= 0:
            return NaN
        return (bid_weighted - ask_weighted) / total


# ---------------------------------------------------------------- parsing


def parse_jsonl_line(line: str | bytes) -> tuple[int, dict[str, Any]]:
    """Parse one stored ``<local recv_ms> <compact JSON>`` line (newline optional)."""
    text = line.decode("utf-8") if isinstance(line, bytes) else line
    text = text.strip()
    recv_text, separator, body = text.partition(" ")
    if not separator or not recv_text:
        raise ValueError("record line must start with '<recv_ms> <json>'")
    payload = json.loads(body)
    if not isinstance(payload, dict):
        raise ValueError("record payload must be a JSON object")
    return int(recv_text), payload


def infer_stream(payload: Mapping[str, Any]) -> str:
    """Infer the stream label (``STREAMS``) from a payload's ``e`` field."""
    event = payload.get("e")
    if event == "depthUpdate":
        return "depth"
    if event == "aggTrade":
        return "agg_trades"
    if event == "markPriceUpdate":
        return "mark_price"
    if event == "forceOrder":
        return "liquidations"
    raise ValueError(f"unknown payload event {event!r}")


def payload_symbol(stream: str, payload: Mapping[str, Any]) -> str:
    """Return the upper-case symbol carried by a payload, or ``''``."""
    if stream == "liquidations":
        order = payload.get("o")
        if isinstance(order, Mapping):
            symbol = order.get("s") or order.get("ps")
            if symbol:
                return str(symbol).upper()
    for key in ("s", "ps"):
        symbol = payload.get(key)
        if symbol:
            return str(symbol).upper()
    return ""


def _required_float(payload: Mapping[str, Any], key: str, context: str) -> float:
    if key not in payload:
        raise ValueError(f"{context} missing {key!r}")
    return _as_float(payload[key], f"{context} field {key!r}")


def _optional_float(payload: Mapping[str, Any], key: str, context: str) -> float:
    value = payload.get(key)
    if value is None or value == "":
        return NaN
    return _as_float(value, f"{context} field {key!r}")


def _as_float(value: Any, context: str) -> float:
    try:
        number = float(value)
    except (TypeError, ValueError) as exc:
        raise ValueError(f"{context} is not a number: {value!r}") from exc
    if not math.isfinite(number):
        raise ValueError(f"{context} must be finite: {value!r}")
    return number


def _optional_int(payload: Mapping[str, Any], key: str, context: str) -> int:
    value = payload.get(key)
    if value is None or value == "":
        return 0
    try:
        return int(value)
    except (TypeError, ValueError) as exc:
        raise ValueError(f"{context} field {key!r} is not an integer: {value!r}") from exc


def parse_agg_trade(payload: Mapping[str, Any]) -> AggTrade:
    """Parse one ``aggTrade`` payload, encoding taker side from ``m``.

    ``m`` is Binance's "buyer is market maker" flag: ``m=False`` is an
    aggressive (taker) buy, ``m=True`` an aggressive (taker) sell.
    """
    context = "aggTrade"
    event_ms = _optional_int(payload, "E", context)
    symbol = str(payload.get("s", "")).upper()
    price = _required_float(payload, "p", context)
    quantity = _required_float(payload, "q", context)
    maker = payload.get("m")
    if not isinstance(maker, bool):
        raise ValueError(f"{context} field 'm' must be a boolean, got {maker!r}")
    return AggTrade(
        event_ms=event_ms,
        symbol=symbol,
        price=price,
        quantity=quantity,
        notional=price * quantity,
        is_buyer_maker=maker,
        taker_buy=not maker,
    )


def parse_mark_price(payload: Mapping[str, Any]) -> MarkPrice:
    """Parse one ``markPriceUpdate`` payload (``p`` mark, ``r`` funding, ``T`` next)."""
    context = "markPriceUpdate"
    event_ms = _optional_int(payload, "E", context)
    symbol = str(payload.get("s", "")).upper()
    mark = _required_float(payload, "p", context)
    index = _optional_float(payload, "i", context)
    funding = _optional_float(payload, "r", context)
    next_funding = _optional_float(payload, "T", context)
    return MarkPrice(
        event_ms=event_ms,
        symbol=symbol,
        mark_price=mark,
        index_price=index,
        funding_rate=funding,
        next_funding_ms=next_funding,
    )


def parse_liquidation(payload: Mapping[str, Any]) -> Liquidation:
    """Parse one ``forceOrder`` payload using ``z`` qty and ``ap`` average price."""
    context = "forceOrder"
    order = payload.get("o")
    if not isinstance(order, Mapping):
        raise ValueError("forceOrder payload missing order object 'o'")
    event_ms = _optional_int(payload, "E", context)
    symbol = str(order.get("s") or order.get("ps") or payload.get("s") or "").upper()
    side = str(order.get("S", "")).upper()
    if side not in ("BUY", "SELL"):
        raise ValueError(f"forceOrder order side must be BUY or SELL, got {side!r}")

    quantity = NaN
    for key in ("z", "l", "q"):
        try:
            candidate = _optional_float(order, key, context)
        except ValueError:
            continue
        if math.isfinite(candidate) and candidate > 0:
            quantity = candidate
            break
    if not math.isfinite(quantity):
        raise ValueError("forceOrder order missing positive filled quantity (z/l/q)")

    price = NaN
    average = _optional_float(order, "ap", context)
    if math.isfinite(average) and average > 0:
        price = average
    else:
        price = _required_float(order, "p", context)
        if price <= 0:
            raise ValueError(f"forceOrder price must be positive, got {price!r}")
    return Liquidation(
        event_ms=event_ms,
        symbol=symbol,
        side=side,
        quantity=quantity,
        price=price,
        notional=quantity * price,
    )


def _parse_levels(raw: Any, *, descending: bool) -> list[tuple[float, float]]:
    if isinstance(raw, (str, bytes)) or not isinstance(raw, Sequence):
        raise ValueError("depth levels must be a sequence of [price, qty] pairs")
    by_price: dict[float, float] = {}
    for level in raw:
        if isinstance(level, (str, bytes)) or not isinstance(level, Sequence) or len(level) < 2:
            raise ValueError(f"invalid depth level {level!r}")
        price = _as_float(level[0], "depth level price")
        qty = _as_float(level[1], "depth level quantity")
        if price <= 0 or qty < 0:
            raise ValueError(f"invalid depth level price/qty: {level!r}")
        by_price[price] = qty
    levels = [(price, qty) for price, qty in by_price.items() if qty > 0]
    levels.sort(key=lambda pair: pair[0], reverse=descending)
    return levels


def book_feature_values(book: BookState) -> dict[str, float]:
    """Return the six book feature values for one ``BookState`` (NaN if invalid)."""
    if not book.valid:
        return {name: NaN for name in BOOK_FEATURES}
    return {
        "mid_price": book.mid_price(),
        "spread_bps": book.spread_bps(),
        "microprice": book.microprice(),
        "book_imb_5": book.notional_imbalance(5),
        "book_imb_10": book.notional_imbalance(10),
        "book_depth_weighted_imb": book.depth_weighted_imbalance(10),
    }


# ---------------------------------------------------------------- grid builder


def build_grid(start_ms: int, end_ms: int, step_ms: int) -> np.ndarray:
    """Return a UTC epoch-ms grid ``[start_ms, end_ms)`` with step ``step_ms``."""
    if step_ms <= 0:
        raise ValueError("step_ms must be positive")
    if end_ms < start_ms:
        raise ValueError("end_ms must be >= start_ms")
    return np.arange(start_ms, end_ms, step_ms, dtype=np.int64)


def _normalise_feed(
    items: Iterable[tuple[int, Mapping[str, Any]]] | None, label: str
) -> list[tuple[int, Mapping[str, Any]]]:
    if items is None:
        return []
    out: list[tuple[int, Mapping[str, Any]]] = []
    for item in items:
        if isinstance(item, (str, bytes)) or not isinstance(item, (tuple, list)) or len(item) != 2:
            raise ValueError(f"{label} records must be (recv_ms, payload) pairs")
        recv_ms, payload = item
        if not isinstance(payload, Mapping):
            raise ValueError(f"{label} payload must be a mapping")
        out.append((int(recv_ms), payload))
    out.sort(key=lambda pair: pair[0])
    return out


def _add_mixed_records(
    records: Iterable[Any], feeds: dict[str, list[tuple[int, Mapping[str, Any]]]]
) -> None:
    for item in records:
        if isinstance(item, StreamRecord):
            recv_ms, stream, payload = item.recv_ms, item.stream, item.payload
        elif isinstance(item, (tuple, list)) and len(item) == 3:
            recv_ms, stream, payload = item
        elif isinstance(item, (tuple, list)) and len(item) == 2:
            recv_ms, payload = item
            if not isinstance(payload, Mapping):
                raise ValueError("record payload must be a mapping")
            stream = infer_stream(payload)
        else:
            raise ValueError(
                "records must be StreamRecord, (recv_ms, stream, payload) or (recv_ms, payload)"
            )
        if stream not in STREAMS:
            raise ValueError(f"unknown stream {stream!r}; expected one of {STREAMS}")
        if not isinstance(payload, Mapping):
            raise ValueError("record payload must be a mapping")
        feeds[stream].append((int(recv_ms), payload))


def _symbol_matches(stream: str, payload: Mapping[str, Any], symbol: str) -> bool:
    found = payload_symbol(stream, payload)
    return not found or found == symbol


def build_feature_table(
    grid_ms: Iterable[int],
    symbol: str,
    *,
    depth: Iterable[tuple[int, Mapping[str, Any]]] | None = None,
    agg_trades: Iterable[tuple[int, Mapping[str, Any]]] | None = None,
    mark_price: Iterable[tuple[int, Mapping[str, Any]]] | None = None,
    liquidations: Iterable[tuple[int, Mapping[str, Any]]] | None = None,
    records: Iterable[Any] | None = None,
    trade_window_ms: int = 1_000,
    liquidation_window_ms: int = 10_000,
    max_age_ms: Mapping[str, int] | None = None,
) -> FeatureTable:
    """Build the causally-aligned feature table for one symbol over ``grid_ms``.

    Records may be passed as per-feed iterables of ``(recv_ms, payload)`` pairs
    or as one mixed ``records`` iterable of ``StreamRecord``,
    ``(recv_ms, stream, payload)`` or ``(recv_ms, payload)`` items (stream
    inferred from ``e``). Both forms may be combined. Payloads whose own symbol
    differs from ``symbol`` are ignored.

    Every grid row at ``t`` uses only records with ``recv_ms <= t``. Windows are
    half-open ``(t - window_ms, t]``. Derived features are NaN for a feed with
    no record or with age above ``max_age_ms`` (default ``DEFAULT_STALE_MS``);
    age and stale columns always report the observed state.
    """
    if not symbol:
        raise ValueError("symbol must be non-empty")
    symbol = symbol.upper()
    if trade_window_ms <= 0:
        raise ValueError("trade_window_ms must be positive")
    if liquidation_window_ms <= 0:
        raise ValueError("liquidation_window_ms must be positive")

    stale_limits = dict(DEFAULT_STALE_MS)
    if max_age_ms is not None:
        for stream, limit in max_age_ms.items():
            if stream not in STREAMS:
                raise ValueError(f"unknown stream {stream!r} in max_age_ms")
            if int(limit) < 0:
                raise ValueError(f"max_age_ms[{stream!r}] must be non-negative")
            stale_limits[stream] = int(limit)

    times = np.asarray(list(grid_ms), dtype=np.int64)
    if times.ndim != 1:
        raise ValueError("grid_ms must be one-dimensional")
    if times.size > 1 and np.any(np.diff(times) <= 0):
        raise ValueError("grid_ms must be strictly increasing")

    feeds: dict[str, list[tuple[int, Mapping[str, Any]]]] = {stream: [] for stream in STREAMS}
    for stream, feed in (
        ("depth", depth),
        ("agg_trades", agg_trades),
        ("mark_price", mark_price),
        ("liquidations", liquidations),
    ):
        feeds[stream].extend(_normalise_feed(feed, stream))
    if records is not None:
        _add_mixed_records(records, feeds)
    for stream in STREAMS:
        feeds[stream] = [
            (recv_ms, payload)
            for recv_ms, payload in feeds[stream]
            if _symbol_matches(stream, payload, symbol)
        ]
        feeds[stream].sort(key=lambda pair: pair[0])

    depth_records = feeds["depth"]
    trade_records = [
        (recv_ms, parse_agg_trade(payload)) for recv_ms, payload in feeds["agg_trades"]
    ]
    mark_records = [
        (recv_ms, parse_mark_price(payload)) for recv_ms, payload in feeds["mark_price"]
    ]
    liq_records = [
        (recv_ms, parse_liquidation(payload)) for recv_ms, payload in feeds["liquidations"]
    ]

    index = {name: column for column, name in enumerate(FEATURE_NAMES)}
    values = np.full((times.size, len(FEATURE_NAMES)), np.nan, dtype=np.float64)
    book = BookState()
    latest_mark: MarkPrice | None = None

    trade_window: deque[tuple[int, float, float, bool]] = deque()
    trade_buy_qty = 0.0
    trade_sell_qty = 0.0
    trade_buy_notional = 0.0
    trade_sell_notional = 0.0
    trade_count = 0

    liq_window: deque[tuple[int, str, float]] = deque()
    liq_buy_notional = 0.0
    liq_sell_notional = 0.0

    last_recv: dict[str, int | None] = {stream: None for stream in STREAMS}
    depth_pos = trade_pos = mark_pos = liq_pos = 0

    for row, grid_time in enumerate(times.tolist()):
        while depth_pos < len(depth_records) and depth_records[depth_pos][0] <= grid_time:
            recv_ms, payload = depth_records[depth_pos]
            book.apply(payload)
            last_recv["depth"] = recv_ms
            depth_pos += 1

        while trade_pos < len(trade_records) and trade_records[trade_pos][0] <= grid_time:
            recv_ms, trade = trade_records[trade_pos]
            trade_window.append((recv_ms, trade.quantity, trade.notional, trade.taker_buy))
            trade_count += 1
            if trade.taker_buy:
                trade_buy_qty += trade.quantity
                trade_buy_notional += trade.notional
            else:
                trade_sell_qty += trade.quantity
                trade_sell_notional += trade.notional
            last_recv["agg_trades"] = recv_ms
            trade_pos += 1
        while trade_window and trade_window[0][0] <= grid_time - trade_window_ms:
            _, quantity, notional, taker_buy = trade_window.popleft()
            trade_count -= 1
            if taker_buy:
                trade_buy_qty -= quantity
                trade_buy_notional -= notional
            else:
                trade_sell_qty -= quantity
                trade_sell_notional -= notional

        while mark_pos < len(mark_records) and mark_records[mark_pos][0] <= grid_time:
            recv_ms, latest_mark = mark_records[mark_pos]
            last_recv["mark_price"] = recv_ms
            mark_pos += 1

        while liq_pos < len(liq_records) and liq_records[liq_pos][0] <= grid_time:
            recv_ms, liquidation = liq_records[liq_pos]
            liq_window.append((recv_ms, liquidation.side, liquidation.notional))
            if liquidation.side == "BUY":
                liq_buy_notional += liquidation.notional
            else:
                liq_sell_notional += liquidation.notional
            last_recv["liquidations"] = recv_ms
            liq_pos += 1
        while liq_window and liq_window[0][0] <= grid_time - liquidation_window_ms:
            _, side, notional = liq_window.popleft()
            if side == "BUY":
                liq_buy_notional -= notional
            else:
                liq_sell_notional -= notional

        ages: dict[str, float] = {}
        stale: dict[str, bool] = {}
        for stream in STREAMS:
            last = last_recv[stream]
            if last is None:
                age = NaN
                is_stale = True
            else:
                age = float(grid_time - last)
                is_stale = age > stale_limits[stream]
            ages[stream] = age
            stale[stream] = is_stale
            values[row, index[f"{stream}_age_ms"]] = age
            values[row, index[f"{stream}_stale"]] = 1.0 if is_stale else 0.0

        if not stale["depth"]:
            for name, value in book_feature_values(book).items():
                values[row, index[name]] = value

        if not stale["agg_trades"]:
            total_notional = trade_buy_notional + trade_sell_notional
            total_qty = trade_buy_qty + trade_sell_qty
            values[row, index["trade_count"]] = float(trade_count)
            values[row, index["trade_buy_qty"]] = trade_buy_qty
            values[row, index["trade_sell_qty"]] = trade_sell_qty
            values[row, index["trade_buy_notional"]] = trade_buy_notional
            values[row, index["trade_sell_notional"]] = trade_sell_notional
            if total_notional > 0:
                values[row, index["trade_imbalance"]] = (
                    trade_buy_notional - trade_sell_notional
                ) / total_notional
            if total_qty > 0:
                values[row, index["trade_vwap"]] = total_notional / total_qty

        if not stale["mark_price"] and latest_mark is not None:
            values[row, index["mark_price"]] = latest_mark.mark_price
            values[row, index["funding_rate"]] = latest_mark.funding_rate
            values[row, index["next_funding_ms"]] = latest_mark.next_funding_ms
            mid = book.mid_price() if not stale["depth"] else NaN
            if math.isfinite(mid) and mid > 0:
                values[row, index["mark_basis_bps"]] = (
                    (latest_mark.mark_price - mid) / mid * 10_000.0
                )

        if not stale["liquidations"]:
            total_liq = liq_buy_notional + liq_sell_notional
            values[row, index["liq_buy_notional"]] = liq_buy_notional
            values[row, index["liq_sell_notional"]] = liq_sell_notional
            if total_liq > 0:
                values[row, index["liq_imbalance"]] = (
                    liq_buy_notional - liq_sell_notional
                ) / total_liq

    return FeatureTable(times_ms=times, names=FEATURE_NAMES, values=values)
