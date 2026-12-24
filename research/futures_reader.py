"""Read-only reader and integrity summary for the futures market-data recorder.

The recorder (``futures_recorder.py``) writes files under::

    <out>/YYYY-MM-DD/<SYMBOL>/<stream>-<HH>.jsonl.zst

where ``stream`` is one of ``depth``, ``agg_trades``, ``mark_price`` or
``liquidations``.  Each decompressed line is ``<local recv_ms> <compact JSON>\\n``.
The first field is the recorder's local receive time in epoch milliseconds; the
JSON payload is the Binance USD-M WebSocket ``data`` object unchanged.

Payload assumptions verified against read-only samples from the live 2026-12-24
recording:

* ``depthUpdate``: ``e``, ``E`` (event ms), ``T`` (engine/transaction ms), ``s``,
  ``U``/``u``/``pu`` (update ids), ``b``/``a`` (lists of ``[price, qty]`` string
  pairs).  Extra keys such as ``ps`` and ``st`` are tolerated.
* ``aggTrade``: ``e``, ``E``, ``T``, ``s``, ``a`` (aggregate id), ``p``/``q``
  (price/quantity strings), ``m`` (buyer-maker flag); extras (``nq``, ``f``,
  ``l``, ``st``) are tolerated.
* ``markPriceUpdate``: ``e``, ``E``, ``s``, ``p`` (mark price), ``i`` (index
  price), ``P`` (estimated settle price), ``r`` (funding rate string); ``ap`` and
  ``T`` (next funding time, ms) are present in live data.  ``T`` is *not* the
  event time; latency uses ``E``.
* ``forceOrder``: ``e``, ``E``, ``o`` with ``o.s`` (symbol), ``o.S`` (side),
  ``o.q``/``o.p``/``o.ap``/``o.l``/``o.z`` (strings), ``o.X`` (status) and
  ``o.T`` (order trade time, ms).  Latency uses the outer ``E``.

Files are opened read-only.  Decompression streams frame by frame with
``zstandard.ZstdDecompressor().decompressobj()`` so concatenated zstd frames
(recorder restarts append a new frame to the same hour file) are decoded in
order.  An hour file still being appended by the live recorder has an open,
not-yet-finalised zstd frame; all flushed complete lines are returned and the
open tail frame is reported as ``unterminated_tail_frames`` rather than treated
as an error.  Truncated/corrupt compressed bytes and an incomplete last line are
tolerated and counted; files are never modified.

CLI::

    uv run python futures_reader.py summary --dir /mnt/dados/cryptobot/futures
    uv run python futures_reader.py summary --dir /mnt/dados/cryptobot/futures --json
"""

from __future__ import annotations

import argparse
import json
import math
import re
import sys
from collections.abc import Iterator
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

import zstandard as zstd

STREAM_LABELS = ("depth", "agg_trades", "mark_price", "liquidations")
_FILE_RE = re.compile(r"^(depth|agg_trades|mark_price|liquidations)-(\d{2})\.jsonl\.zst$")
_DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
_CHUNK_SIZE = 64 * 1024
_MS_PER_HOUR = 3_600_000.0
_MS_PER_DAY = 86_400_000.0


@dataclass(frozen=True)
class DataFile:
    """One recorder hour file parsed from its path."""

    path: Path
    date: str
    symbol: str
    stream: str
    hour: int


@dataclass(frozen=True)
class Record:
    """One validated record decoded from a recorder file."""

    recv_ms: int
    symbol: str
    stream: str
    event_ms: int
    payload: dict[str, Any]
    line_no: int
    path: Path

    @property
    def latency_ms(self) -> int:
        return self.recv_ms - self.event_ms


@dataclass
class LatencyStats:
    """Bounded-memory latency distribution (millisecond histogram)."""

    count: int = 0
    total_ms: int = 0
    min_ms: int | None = None
    max_ms: int | None = None
    negative: int = 0
    _hist: dict[int, int] = field(default_factory=dict, repr=False)

    def add(self, value_ms: int) -> None:
        self.count += 1
        self.total_ms += value_ms
        if self.min_ms is None or value_ms < self.min_ms:
            self.min_ms = value_ms
        if self.max_ms is None or value_ms > self.max_ms:
            self.max_ms = value_ms
        if value_ms < 0:
            self.negative += 1
        # Keep the histogram bounded even if a clock skew produces many values.
        key = value_ms
        if key < -10_000 or key > 10_000:
            key = int(round(key / 1_000) * 1_000)
        self._hist[key] = self._hist.get(key, 0) + 1

    def merge(self, other: LatencyStats) -> None:
        if other.count == 0:
            return
        self.count += other.count
        self.total_ms += other.total_ms
        self.negative += other.negative
        if other.min_ms is not None:
            self.min_ms = (
                other.min_ms if self.min_ms is None else min(self.min_ms, other.min_ms)
            )
        if other.max_ms is not None:
            self.max_ms = (
                other.max_ms if self.max_ms is None else max(self.max_ms, other.max_ms)
            )
        for key, count in other._hist.items():
            self._hist[key] = self._hist.get(key, 0) + count

    def quantile(self, fraction: float) -> float | None:
        if self.count == 0:
            return None
        if fraction <= 0:
            return float(self.min_ms) if self.min_ms is not None else None
        if fraction >= 1:
            return float(self.max_ms) if self.max_ms is not None else None
        target = max(1, math.ceil(fraction * self.count))
        seen = 0
        for key in sorted(self._hist):
            seen += self._hist[key]
            if seen >= target:
                return float(key)
        return float(self.max_ms) if self.max_ms is not None else None

    def summary(self) -> dict[str, Any]:
        mean = self.total_ms / self.count if self.count else None
        return {
            "count": self.count,
            "mean_ms": mean,
            "min_ms": self.min_ms,
            "p50_ms": self.quantile(0.50),
            "p95_ms": self.quantile(0.95),
            "p99_ms": self.quantile(0.99),
            "max_ms": self.max_ms,
            "negative": self.negative,
        }


@dataclass
class FileStats:
    """Integrity counters and time bounds for one recorder file."""

    path: Path
    date: str = ""
    symbol: str = ""
    stream: str = ""
    hour: int | None = None
    compressed_bytes: int = 0
    uncompressed_bytes: int = 0
    records: int = 0
    bad_lines: int = 0
    incomplete_lines: int = 0
    corrupt_frames: int = 0
    unterminated_tail_frames: int = 0
    first_recv_ms: int | None = None
    last_recv_ms: int | None = None
    first_event_ms: int | None = None
    last_event_ms: int | None = None
    latency: LatencyStats = field(default_factory=LatencyStats)
    bad_samples: list[str] = field(default_factory=list)
    error: str | None = None

    def add_record(self, record: Record) -> None:
        self.records += 1
        if self.first_recv_ms is None or record.recv_ms < self.first_recv_ms:
            self.first_recv_ms = record.recv_ms
        if self.last_recv_ms is None or record.recv_ms > self.last_recv_ms:
            self.last_recv_ms = record.recv_ms
        if self.first_event_ms is None or record.event_ms < self.first_event_ms:
            self.first_event_ms = record.event_ms
        if self.last_event_ms is None or record.event_ms > self.last_event_ms:
            self.last_event_ms = record.event_ms
        self.latency.add(record.latency_ms)

    def note_bad_line(self, line_no: int, reason: str) -> None:
        self.bad_lines += 1
        if len(self.bad_samples) < 3:
            self.bad_samples.append(f"line {line_no}: {reason}")
        if self.error is None:
            self.error = f"line {line_no}: {reason}"


def discover_files(root: Path) -> list[DataFile]:
    """Return sorted recorder hour files under ``root``.

    Only paths matching ``YYYY-MM-DD/<SYMBOL>/<stream>-<HH>.jsonl.zst`` with a
    known stream label and hour 00-23 are returned.  ``status.json`` and other
    files are ignored.  The directory is never modified.
    """
    root = Path(root)
    if not root.exists():
        raise FileNotFoundError(f"directory not found: {root}")
    if not root.is_dir():
        raise NotADirectoryError(f"not a directory: {root}")
    files: list[DataFile] = []
    for date_dir in sorted(root.iterdir()):
        if not date_dir.is_dir() or not _DATE_RE.match(date_dir.name):
            continue
        for symbol_dir in sorted(date_dir.iterdir()):
            if not symbol_dir.is_dir():
                continue
            symbol = symbol_dir.name.upper()
            for path in sorted(symbol_dir.iterdir()):
                if not path.is_file():
                    continue
                match = _FILE_RE.match(path.name)
                if match is None:
                    continue
                stream, hour_text = match.groups()
                hour = int(hour_text)
                if not 0 <= hour <= 23:
                    continue
                files.append(
                    DataFile(
                        path=path,
                        date=date_dir.name,
                        symbol=symbol,
                        stream=stream,
                        hour=hour,
                    )
                )
    files.sort(key=lambda f: (f.date, f.symbol, f.stream, f.hour, f.path.name))
    return files


def _infer_stream(path: Path) -> str | None:
    match = _FILE_RE.match(path.name)
    return match.group(1) if match else None


def _infer_symbol(path: Path) -> str | None:
    parent = path.parent.name
    return parent.upper() if parent else None


def _infer_date_hour(path: Path) -> tuple[str, int | None]:
    match = _FILE_RE.match(path.name)
    hour = int(match.group(2)) if match else None
    date = path.parent.parent.name
    return (date if _DATE_RE.match(date) else ""), hour


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _is_nonempty_str(value: Any) -> bool:
    return isinstance(value, str) and bool(value)


def _validate_levels(levels: Any, field_name: str) -> str | None:
    if not isinstance(levels, list):
        return f"{field_name} must be a list"
    for index, level in enumerate(levels):
        if not isinstance(level, (list, tuple)) or len(level) != 2:
            return f"{field_name}[{index}] must be a [price, qty] pair"
        if not (_is_nonempty_str(level[0]) and _is_nonempty_str(level[1])):
            return f"{field_name}[{index}] price/qty must be strings"
    return None


def validate_payload(
    stream: str, payload: Any, expected_symbol: str | None = None
) -> str | None:
    """Return an error reason when ``payload`` does not match ``stream``.

    Validation checks the documented JSON event name, required keys and value
    types (begin/end epoch milliseconds as integers, prices/quantities as
    strings).  Unknown extra keys are allowed.  When ``expected_symbol`` is
    given the payload symbol must match the directory symbol.
    """
    if stream not in STREAM_LABELS:
        return f"unknown stream {stream!r}"
    if not isinstance(payload, dict):
        return "payload is not a JSON object"
    event = payload.get("e")
    expected_event = {
        "depth": "depthUpdate",
        "agg_trades": "aggTrade",
        "mark_price": "markPriceUpdate",
        "liquidations": "forceOrder",
    }[stream]
    if event != expected_event:
        return f"event {event!r} does not match stream {stream!r}"
    if not _is_int(payload.get("E")):
        return "missing or invalid E"
    if not _is_int(payload.get("T")) and stream in ("depth", "agg_trades"):
        return "missing or invalid T"

    if stream == "depth":
        for key in ("U", "u", "pu"):
            if not _is_int(payload.get(key)):
                return f"missing or invalid {key}"
        if not _is_nonempty_str(payload.get("s")):
            return "missing or invalid s"
        err = _validate_levels(payload.get("b"), "b")
        if err:
            return err
        err = _validate_levels(payload.get("a"), "a")
        if err:
            return err
        symbol = payload["s"]
    elif stream == "agg_trades":
        if not _is_nonempty_str(payload.get("s")):
            return "missing or invalid s"
        if not _is_int(payload.get("a")):
            return "missing or invalid a"
        for key in ("p", "q"):
            if not _is_nonempty_str(payload.get(key)):
                return f"missing or invalid {key}"
        if not isinstance(payload.get("m"), bool):
            return "missing or invalid m"
        symbol = payload["s"]
    elif stream == "mark_price":
        if not _is_nonempty_str(payload.get("s")):
            return "missing or invalid s"
        for key in ("p", "i", "P", "r"):
            if not _is_nonempty_str(payload.get(key)):
                return f"missing or invalid {key}"
        if "T" in payload and not _is_int(payload.get("T")):
            return "invalid T"
        symbol = payload["s"]
    else:  # liquidations
        order = payload.get("o")
        if not isinstance(order, dict):
            return "missing or invalid o"
        if not _is_nonempty_str(order.get("s")):
            return "missing or invalid o.s"
        if "S" in order and order.get("S") not in ("BUY", "SELL"):
            return "invalid o.S"
        for key in ("q", "p", "ap", "l", "z"):
            if key in order and not isinstance(order.get(key), str):
                return f"invalid o.{key}"
        if "T" in order and not _is_int(order.get("T")):
            return "invalid o.T"
        symbol = order["s"]

    if expected_symbol is not None and symbol.upper() != expected_symbol.upper():
        return f"symbol {symbol!r} does not match directory symbol {expected_symbol!r}"
    return None


def _payload_event_ms(stream: str, payload: dict[str, Any]) -> int | None:
    value = payload.get("E")
    if not _is_int(value):
        return None
    return value


def _iter_decompressed_lines(path: Path, stats: FileStats) -> Iterator[bytes]:
    """Yield complete line bytes from a possibly live/truncated zstd file.

    Handles concatenated frames and an open/unfinalised tail frame.  Truncated
    or corrupt compressed data increments ``stats.corrupt_frames`` or
    ``stats.unterminated_tail_frames``; an incomplete last line is counted in
    ``stats.incomplete_lines`` and skipped.
    """
    try:
        stats.compressed_bytes = path.stat().st_size
    except OSError as exc:
        stats.error = f"stat failed: {exc}"
        return

    dctx = zstd.ZstdDecompressor()
    obj = dctx.decompressobj()
    pending_frame = False
    corrupt = False
    buf = bytearray()

    with path.open("rb") as handle:
        while not corrupt:
            chunk = handle.read(_CHUNK_SIZE)
            if not chunk:
                break
            data = chunk
            while data:
                pending_frame = True
                try:
                    out = obj.decompress(data)
                except zstd.ZstdError as exc:
                    stats.corrupt_frames += 1
                    stats.error = f"{type(exc).__name__}: {exc}"
                    corrupt = True
                    pending_frame = False
                    break
                if out:
                    stats.uncompressed_bytes += len(out)
                    buf.extend(out)
                if obj.eof:
                    pending_frame = False
                    data = obj.unused_data
                    obj = dctx.decompressobj()
                else:
                    data = b""
                while True:
                    newline = buf.find(b"\n")
                    if newline < 0:
                        break
                    line = bytes(buf[:newline])
                    del buf[: newline + 1]
                    yield line

    if pending_frame:
        stats.unterminated_tail_frames += 1
    if buf and not corrupt:
        stats.incomplete_lines += 1


def iter_records(
    path: Path,
    *,
    stream: str | None = None,
    symbol: str | None = None,
    validate: bool = True,
    stats: FileStats | None = None,
) -> Iterator[Record]:
    """Stream validated records from one recorder file read-only.

    Malformed lines, corrupt frames and incomplete tails are counted in
    ``stats`` (a fresh :class:`FileStats` is used when omitted) and never raise.
    ``stream`` and ``symbol`` are inferred from the path layout when omitted.
    """
    path = Path(path)
    stream = stream or _infer_stream(path)
    if stream not in STREAM_LABELS:
        raise ValueError(f"cannot determine stream for {path}")
    symbol = symbol or _infer_symbol(path) or ""
    date, hour = _infer_date_hour(path)
    if stats is None:
        stats = FileStats(
            path=path, date=date, symbol=symbol, stream=stream, hour=hour
        )

    expected_symbol = symbol or None
    line_no = 0
    for raw_line in _iter_decompressed_lines(path, stats):
        line_no += 1
        if raw_line.endswith(b"\r"):
            raw_line = raw_line[:-1]
        separator = raw_line.find(b" ")
        if separator <= 0:
            stats.note_bad_line(line_no, "missing receive timestamp prefix")
            continue
        try:
            recv_ms = int(raw_line[:separator])
        except ValueError:
            stats.note_bad_line(line_no, "invalid receive timestamp")
            continue
        if recv_ms < 0:
            stats.note_bad_line(line_no, "negative receive timestamp")
            continue
        body = raw_line[separator + 1 :]
        if not body:
            stats.note_bad_line(line_no, "empty payload")
            continue
        try:
            payload = json.loads(body)
        except (ValueError, TypeError) as exc:
            stats.note_bad_line(line_no, f"malformed JSON: {exc}")
            continue
        if validate:
            reason = validate_payload(stream, payload, expected_symbol)
            if reason:
                stats.note_bad_line(line_no, reason)
                continue
        if not isinstance(payload, dict):
            stats.note_bad_line(line_no, "payload is not a JSON object")
            continue
        event_ms = _payload_event_ms(stream, payload)
        if event_ms is None:
            stats.note_bad_line(line_no, "missing or invalid event time E")
            continue
        record = Record(
            recv_ms=recv_ms,
            symbol=symbol,
            stream=stream,
            event_ms=event_ms,
            payload=payload,
            line_no=line_no,
            path=path,
        )
        stats.add_record(record)
        yield record


def read_records(path: Path, **kwargs: Any) -> list[Record]:
    """Eager helper returning all records from :func:`iter_records`."""
    return list(iter_records(path, **kwargs))


def scan_file(
    path: Path,
    *,
    stream: str | None = None,
    symbol: str | None = None,
    validate: bool = True,
) -> FileStats:
    """Scan one recorder file without retaining records and return its stats."""
    path = Path(path)
    stream = stream or _infer_stream(path)
    symbol = symbol or _infer_symbol(path) or ""
    date, hour = _infer_date_hour(path)
    stats = FileStats(
        path=path, date=date, symbol=symbol, stream=stream or "", hour=hour
    )
    for _ in iter_records(
        path, stream=stream, symbol=symbol, validate=validate, stats=stats
    ):
        pass
    return stats


def _merge_bound(current: int | None, value: int | None, *, newest: bool) -> int | None:
    if value is None:
        return current
    if current is None:
        return value
    return max(current, value) if newest else min(current, value)


@dataclass
class SlotSummary:
    """Aggregated integrity summary for one symbol/stream (or totals)."""

    symbol: str
    stream: str
    files: int = 0
    compressed_bytes: int = 0
    uncompressed_bytes: int = 0
    records: int = 0
    bad_lines: int = 0
    incomplete_lines: int = 0
    corrupt_frames: int = 0
    unterminated_tail_frames: int = 0
    first_recv_ms: int | None = None
    last_recv_ms: int | None = None
    first_event_ms: int | None = None
    last_event_ms: int | None = None
    latency: LatencyStats = field(default_factory=LatencyStats)
    hours_by_date: dict[str, set[int]] = field(default_factory=dict)

    def add_file(self, date: str, hour: int, stats: FileStats) -> None:
        self.files += 1
        self.compressed_bytes += stats.compressed_bytes
        self.uncompressed_bytes += stats.uncompressed_bytes
        self.records += stats.records
        self.bad_lines += stats.bad_lines
        self.incomplete_lines += stats.incomplete_lines
        self.corrupt_frames += stats.corrupt_frames
        self.unterminated_tail_frames += stats.unterminated_tail_frames
        self.first_recv_ms = _merge_bound(
            self.first_recv_ms, stats.first_recv_ms, newest=False
        )
        self.last_recv_ms = _merge_bound(
            self.last_recv_ms, stats.last_recv_ms, newest=True
        )
        self.first_event_ms = _merge_bound(
            self.first_event_ms, stats.first_event_ms, newest=False
        )
        self.last_event_ms = _merge_bound(
            self.last_event_ms, stats.last_event_ms, newest=True
        )
        self.latency.merge(stats.latency)
        self.hours_by_date.setdefault(date, set()).add(hour)

    def to_dict(self, *, include_hours: bool = True) -> dict[str, Any]:
        data: dict[str, Any] = {
            "files": self.files,
            "compressed_bytes": self.compressed_bytes,
            "uncompressed_bytes": self.uncompressed_bytes,
            "records": self.records,
            "bad_lines": self.bad_lines,
            "incomplete_lines": self.incomplete_lines,
            "corrupt_frames": self.corrupt_frames,
            "unterminated_tail_frames": self.unterminated_tail_frames,
            "first_recv_ms": self.first_recv_ms,
            "first_recv": _iso(self.first_recv_ms),
            "last_recv_ms": self.last_recv_ms,
            "last_recv": _iso(self.last_recv_ms),
            "first_event_ms": self.first_event_ms,
            "first_event": _iso(self.first_event_ms),
            "last_event_ms": self.last_event_ms,
            "last_event": _iso(self.last_event_ms),
            "latency_ms": self.latency.summary(),
        }
        if include_hours:
            data["hours_by_date"] = {
                date: sorted(hours) for date, hours in sorted(self.hours_by_date.items())
            }
        return data


@dataclass
class Summary:
    """Whole-directory summary produced by :func:`build_summary`."""

    root: Path
    total: SlotSummary
    slots: dict[tuple[str, str], SlotSummary]
    dates: list[str]
    symbols: list[str]
    date_hour_spans: dict[str, tuple[int, int]]
    missing_hours: dict[tuple[str, str], dict[str, list[int]]]

    @property
    def elapsed_hours(self) -> float:
        first = self.total.first_recv_ms
        last = self.total.last_recv_ms
        if first is None or last is None or last <= first:
            return 0.0
        return (last - first) / _MS_PER_HOUR

    @property
    def projected_compressed_bytes_per_day(self) -> int | None:
        elapsed = self.elapsed_hours
        if elapsed <= 0:
            return None
        return int(round(self.total.compressed_bytes * _MS_PER_DAY / (elapsed * _MS_PER_HOUR)))

    @property
    def projected_uncompressed_bytes_per_day(self) -> int | None:
        elapsed = self.elapsed_hours
        if elapsed <= 0:
            return None
        return int(round(self.total.uncompressed_bytes * 24.0 / elapsed))

    def to_dict(self) -> dict[str, Any]:
        return {
            "root": str(self.root),
            "dates": self.dates,
            "symbols": self.symbols,
            "streams": list(STREAM_LABELS),
            "totals": self.total.to_dict(include_hours=False),
            "projection": {
                "label": "linear bytes/day projection from elapsed covered window",
                "elapsed_hours": self.elapsed_hours,
                "projected_compressed_bytes_per_day": self.projected_compressed_bytes_per_day,
                "projected_uncompressed_bytes_per_day": (
                    self.projected_uncompressed_bytes_per_day
                ),
            },
            "hours_by_date": {
                date: {
                    "first_hour": span[0],
                    "last_hour": span[1],
                    "expected_hours": list(range(span[0], span[1] + 1)),
                }
                for date, span in sorted(self.date_hour_spans.items())
            },
            "symbols_detail": {
                symbol: {
                    stream: {
                        **self.slots[(symbol, stream)].to_dict(),
                        "missing_hours": self.missing_hours.get((symbol, stream), {}),
                    }
                    for stream in STREAM_LABELS
                }
                for symbol in self.symbols
            },
        }


def build_summary(root: Path, *, validate: bool = True) -> Summary:
    """Scan all recorder files under ``root`` read-only and aggregate stats."""
    root = Path(root)
    files = discover_files(root)
    symbols = sorted({f.symbol for f in files})
    dates = sorted({f.date for f in files})
    slots: dict[tuple[str, str], SlotSummary] = {
        (symbol, stream): SlotSummary(symbol=symbol, stream=stream)
        for symbol in symbols
        for stream in STREAM_LABELS
    }
    total = SlotSummary(symbol="*", stream="*")
    hours_per_date: dict[str, set[int]] = {}

    for data_file in files:
        stats = scan_file(
            data_file.path,
            stream=data_file.stream,
            symbol=data_file.symbol,
            validate=validate,
        )
        total.add_file(data_file.date, data_file.hour, stats)
        slots[(data_file.symbol, data_file.stream)].add_file(
            data_file.date, data_file.hour, stats
        )
        hours_per_date.setdefault(data_file.date, set()).add(data_file.hour)

    date_hour_spans: dict[str, tuple[int, int]] = {
        date: (min(hours), max(hours)) for date, hours in hours_per_date.items()
    }
    missing_hours: dict[tuple[str, str], dict[str, list[int]]] = {}
    for slot_key, slot in slots.items():
        per_date: dict[str, list[int]] = {}
        for date, (first_hour, last_hour) in sorted(date_hour_spans.items()):
            present = slot.hours_by_date.get(date, set())
            missing = [
                hour for hour in range(first_hour, last_hour + 1) if hour not in present
            ]
            if missing:
                per_date[date] = missing
        if per_date:
            missing_hours[slot_key] = per_date

    return Summary(
        root=root,
        total=total,
        slots=slots,
        dates=dates,
        symbols=symbols,
        date_hour_spans=date_hour_spans,
        missing_hours=missing_hours,
    )


def _iso(ms: int | None) -> str | None:
    if ms is None:
        return None
    stamp = datetime.fromtimestamp(ms / 1000.0, UTC)
    return stamp.isoformat(timespec="milliseconds").replace("+00:00", "Z")


def _human_bytes(value: int | None) -> str:
    if value is None:
        return "n/a"
    amount = float(value)
    for unit in ("B", "KiB", "MiB", "GiB", "TiB"):
        if abs(amount) < 1024.0 or unit == "TiB":
            return f"{amount:.1f} {unit}" if unit != "B" else f"{int(value)} B"
        amount /= 1024.0
    return f"{amount:.1f} TiB"


def _fmt_num(value: float | None, digits: int = 1) -> str:
    if value is None:
        return "n/a"
    return f"{value:.{digits}f}"


def format_summary(summary: Summary) -> str:
    """Render a bounded, human-readable summary for a 24 h directory."""
    total = summary.total
    latency = total.latency.summary()
    lines: list[str] = []
    lines.append(f"Futures data summary: {summary.root}")
    lines.append(
        f"Dates: {', '.join(summary.dates) or 'none'} | "
        f"symbols: {len(summary.symbols)} | streams: {len(STREAM_LABELS)} | "
        f"files: {total.files}"
    )
    lines.append("")
    lines.append(
        f"Bytes compressed: {_human_bytes(total.compressed_bytes)} "
        f"({total.compressed_bytes:,} bytes)"
    )
    lines.append(
        f"Bytes uncompressed: {_human_bytes(total.uncompressed_bytes)} "
        f"({total.uncompressed_bytes:,} bytes)"
    )
    lines.append(f"Records: {total.records:,}")
    lines.append(
        f"Bad lines: {total.bad_lines} | incomplete trailing lines: "
        f"{total.incomplete_lines} | corrupt frames: {total.corrupt_frames} | "
        f"unterminated tail frames: {total.unterminated_tail_frames}"
    )
    lines.append(
        f"First recv: {_iso(total.first_recv_ms) or 'n/a'} | "
        f"Last recv: {_iso(total.last_recv_ms) or 'n/a'}"
    )
    lines.append(
        f"First exchange event: {_iso(total.first_event_ms) or 'n/a'} | "
        f"Last exchange event: {_iso(total.last_event_ms) or 'n/a'}"
    )
    elapsed = summary.elapsed_hours
    lines.append(f"Elapsed covered window: {elapsed:.2f} h (first to last recv)")
    lines.append(
        "PROJECTION (clearly labelled linear bytes/day estimate from the "
        f"{elapsed:.2f} h elapsed covered window): "
        f"compressed {_human_bytes(summary.projected_compressed_bytes_per_day)}/day "
        f"({summary.projected_compressed_bytes_per_day or 0:,} bytes/day); "
        f"uncompressed {_human_bytes(summary.projected_uncompressed_bytes_per_day)}/day "
        f"({summary.projected_uncompressed_bytes_per_day or 0:,} bytes/day)"
    )
    lines.append(
        "Receive latency (recv_ms - exchange event E, ms): "
        f"n={latency['count']:,} mean={_fmt_num(latency['mean_ms'])} "
        f"p50={_fmt_num(latency['p50_ms'], 0)} p95={_fmt_num(latency['p95_ms'], 0)} "
        f"p99={_fmt_num(latency['p99_ms'], 0)} min={latency['min_ms']} "
        f"max={latency['max_ms']} negative={latency['negative']}"
    )
    lines.append("")
    lines.append("Per stream:")
    lines.append(
        f"{'stream':<13} {'records':>11} {'compressed':>12} {'uncompressed':>13} "
        f"{'first_recv':<24} {'last_recv':<24} {'lat mean/p95':>13}"
    )
    for stream in STREAM_LABELS:
        slot = SlotSummary(symbol="*", stream=stream)
        for symbol in summary.symbols:
            data = summary.slots[(symbol, stream)]
            slot.files += data.files
            slot.compressed_bytes += data.compressed_bytes
            slot.uncompressed_bytes += data.uncompressed_bytes
            slot.records += data.records
            slot.bad_lines += data.bad_lines
            slot.incomplete_lines += data.incomplete_lines
            slot.corrupt_frames += data.corrupt_frames
            slot.unterminated_tail_frames += data.unterminated_tail_frames
            slot.first_recv_ms = _merge_bound(
                slot.first_recv_ms, data.first_recv_ms, newest=False
            )
            slot.last_recv_ms = _merge_bound(
                slot.last_recv_ms, data.last_recv_ms, newest=True
            )
            slot.latency.merge(data.latency)
        lat = slot.latency.summary()
        lat_text = f"{_fmt_num(lat['mean_ms'])}/{_fmt_num(lat['p95_ms'], 0)}"
        lines.append(
            f"{stream:<13} {slot.records:>11,} {_human_bytes(slot.compressed_bytes):>12} "
            f"{_human_bytes(slot.uncompressed_bytes):>13} "
            f"{(_iso(slot.first_recv_ms) or 'n/a'):<24} "
            f"{(_iso(slot.last_recv_ms) or 'n/a'):<24} {lat_text:>13}"
        )
    lines.append("")
    lines.append(
        "Per symbol/stream hour coverage "
        "(present hour files / observed hours in the directory date span):"
    )
    expected_total = sum(
        last - first + 1 for first, last in summary.date_hour_spans.values()
    )
    header = f"{'symbol':<11} " + " ".join(f"{stream:>15}" for stream in STREAM_LABELS)
    lines.append(header)
    for symbol in summary.symbols:
        cells = []
        for stream in STREAM_LABELS:
            slot = summary.slots[(symbol, stream)]
            present = sum(len(hours) for hours in slot.hours_by_date.values())
            cells.append(f"{present}/{expected_total}".rjust(15))
        lines.append(f"{symbol:<11} " + " ".join(cells))
    lines.append("")
    lines.append(
        "Missing hours per symbol/stream (sparse streams such as liquidations "
        "can legitimately have hours without files):"
    )
    any_missing = False
    for symbol in summary.symbols:
        for stream in STREAM_LABELS:
            missing = summary.missing_hours.get((symbol, stream))
            if not missing:
                continue
            any_missing = True
            rendered = "; ".join(
                f"{date}: {','.join(f'{hour:02d}' for hour in hours)}"
                for date, hours in sorted(missing.items())
            )
            lines.append(f"  {symbol}/{stream}: {rendered}")
    if not any_missing:
        lines.append("  none")
    return "\n".join(lines)


def _parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)
    summary_parser = subparsers.add_parser(
        "summary", help="print read-only integrity summary of a recorder directory"
    )
    summary_parser.add_argument(
        "--dir",
        type=Path,
        required=True,
        help="recorder output directory (for example /mnt/dados/cryptobot/futures)",
    )
    summary_parser.add_argument(
        "--json", action="store_true", help="emit machine-readable JSON"
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = _parse_args(argv)
    if args.command == "summary":
        try:
            summary = build_summary(args.dir)
        except (FileNotFoundError, NotADirectoryError) as exc:
            print(f"error: {exc}", file=sys.stderr)
            return 2
        if args.json:
            print(json.dumps(summary.to_dict(), indent=2, sort_keys=False))
        else:
            print(format_summary(summary))
        return 0
    return 2


if __name__ == "__main__":
    sys.exit(main())
