"""Tests for the read-only futures recorder reader and integrity summary."""

from __future__ import annotations

import io
import json
from datetime import UTC, datetime
from pathlib import Path

import pytest
import zstandard as zstd

import futures_reader as r


def ms_at(hour: int, minute: int = 0, second: int = 0, ms: int = 0) -> int:
    stamp = datetime(2026, 12, 24, hour, minute, second, ms * 1000, tzinfo=UTC)
    return int(stamp.timestamp() * 1000)


def depth_payload(event_ms: int, symbol: str = "BTCUSDT") -> dict:
    return {
        "e": "depthUpdate",
        "E": event_ms,
        "T": event_ms - 1,
        "s": symbol,
        "ps": symbol,
        "U": 100,
        "u": 101,
        "pu": 99,
        "b": [["48333.70", "4.786"], ["48333.60", "0.010"]],
        "a": [["48333.80", "9.214"]],
        "st": 1,
    }


def agg_trade_payload(event_ms: int, symbol: str = "BTCUSDT") -> dict:
    return {
        "e": "aggTrade",
        "E": event_ms,
        "a": 3651121037,
        "s": symbol,
        "p": "48333.80",
        "q": "0.004",
        "nq": "0.004",
        "f": 8582170272,
        "l": 8582170272,
        "T": event_ms - 42,
        "m": False,
        "st": 1,
    }


def mark_price_payload(event_ms: int, symbol: str = "BTCUSDT") -> dict:
    return {
        "e": "markPriceUpdate",
        "E": event_ms,
        "s": symbol,
        "p": "48341.35206897",
        "ap": "48341.35206897",
        "P": "48394.86089359",
        "i": "48358.67130435",
        "r": "0.00010000",
        "T": event_ms + 8 * 3600 * 1000,
        "st": 1,
    }


def liquidation_payload(event_ms: int, symbol: str = "BTCUSDT") -> dict:
    return {
        "e": "forceOrder",
        "E": event_ms,
        "o": {
            "s": symbol,
            "S": "SELL",
            "o": "LIMIT",
            "f": "IOC",
            "q": "0.142",
            "p": "48130.90",
            "ap": "48320.40",
            "X": "FILLED",
            "l": "0.142",
            "z": "0.142",
            "T": event_ms - 1000,
            "ps": symbol,
            "st": 1,
        },
    }


def encode_line(recv_ms: int, payload: dict) -> bytes:
    body = json.dumps(payload, separators=(",", ":")).encode()
    return f"{recv_ms} ".encode() + body + b"\n"


def compress_frames(
    frames: list[list[bytes]], *, close_last: bool = True, level: int = 3
) -> bytes:
    """Compress groups of lines as separate zstd frames (restart layout)."""
    out = bytearray()
    for index, lines in enumerate(frames):
        compressor = zstd.ZstdCompressor(level=level)
        buffer = io.BytesIO()
        writer = compressor.stream_writer(buffer, closefd=False)
        for line in lines:
            writer.write(line)
        writer.flush()
        if close_last or index < len(frames) - 1:
            writer.close()
        out.extend(buffer.getvalue())
    return bytes(out)


def write_file(root: Path, date: str, symbol: str, stream: str, hour: int, data: bytes) -> Path:
    path = root / date / symbol / f"{stream}-{hour:02d}.jsonl.zst"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return path


def write_stream_file(
    root: Path,
    date: str,
    symbol: str,
    stream: str,
    hour: int,
    payloads: list[tuple[int, dict]],
) -> Path:
    lines = [encode_line(recv, payload) for recv, payload in payloads]
    return write_file(root, date, symbol, stream, hour, compress_frames([lines]))


def test_discover_files_and_read_all_streams(tmp_path):
    (tmp_path / "status.json").write_text('{"service": "futures_recorder"}')
    (tmp_path / "notes.txt").write_text("ignored")
    recv = ms_at(14, 0, 1)
    files = [
        write_stream_file(
            tmp_path,
            "2026-12-24",
            "BTCUSDT",
            "depth",
            14,
            [(recv, depth_payload(recv - 25))],
        ),
        write_stream_file(
            tmp_path,
            "2026-12-24",
            "BTCUSDT",
            "agg_trades",
            14,
            [(recv, agg_trade_payload(recv - 30))],
        ),
        write_stream_file(
            tmp_path,
            "2026-12-24",
            "BTCUSDT",
            "mark_price",
            14,
            [(recv, mark_price_payload(recv - 40))],
        ),
        write_stream_file(
            tmp_path,
            "2026-12-24",
            "BTCUSDT",
            "liquidations",
            14,
            [(recv, liquidation_payload(recv - 50))],
        ),
        write_file(
            tmp_path, "2026-12-24", "BTCUSDT", "unknown", 14, b"ignored"
        ),
    ]
    discovered = r.discover_files(tmp_path)
    assert [(f.symbol, f.stream, f.hour) for f in discovered] == [
        ("BTCUSDT", "agg_trades", 14),
        ("BTCUSDT", "depth", 14),
        ("BTCUSDT", "liquidations", 14),
        ("BTCUSDT", "mark_price", 14),
    ]
    assert all(f.date == "2026-12-24" for f in discovered)
    assert files[-1] not in {f.path for f in discovered}
    before = {f.path: f.path.read_bytes() for f in discovered}

    records = {
        f.stream: r.read_records(f.path, stream=f.stream, symbol=f.symbol)
        for f in discovered
    }
    assert [len(records[stream]) for stream in r.STREAM_LABELS] == [1, 1, 1, 1]
    depth = records["depth"][0]
    assert depth.recv_ms == recv
    assert depth.event_ms == recv - 25
    assert depth.latency_ms == 25
    assert depth.line_no == 1
    assert depth.symbol == "BTCUSDT"
    assert depth.payload["b"][0] == ["48333.70", "4.786"]
    assert records["agg_trades"][0].payload["m"] is False
    assert records["mark_price"][0].payload["i"] == "48358.67130435"
    assert records["liquidations"][0].payload["o"]["s"] == "BTCUSDT"
    # Reader is read-only.
    assert {f.path: f.path.read_bytes() for f in discovered} == before


def test_two_concatenated_zstd_frames_restart_append(tmp_path):
    path = write_file(tmp_path, "2026-12-24", "ETHUSDT", "agg_trades", 15, b"")
    first = encode_line(ms_at(15, 0, 0), agg_trade_payload(ms_at(15, 0, 0) - 10, "ETHUSDT"))
    second = encode_line(ms_at(15, 0, 1), agg_trade_payload(ms_at(15, 0, 1) - 10, "ETHUSDT"))
    third = encode_line(ms_at(15, 0, 2), agg_trade_payload(ms_at(15, 0, 2) - 10, "ETHUSDT"))
    path.write_bytes(compress_frames([[first, second], [third]]))
    stats = r.FileStats(path=path)
    records = list(r.iter_records(path, stats=stats))
    assert [rec.line_no for rec in records] == [1, 2, 3]
    assert stats.records == 3
    assert stats.compressed_bytes == path.stat().st_size
    assert stats.uncompressed_bytes == len(first) + len(second) + len(third)
    assert stats.corrupt_frames == 0
    assert stats.unterminated_tail_frames == 0
    assert stats.incomplete_lines == 0
    assert stats.bad_lines == 0


def test_open_live_frame_flushed_without_close(tmp_path):
    path = write_file(tmp_path, "2026-12-24", "BTCUSDT", "depth", 20, b"")
    lines = [
        encode_line(ms_at(20, 0, 0, 100), depth_payload(ms_at(20, 0, 0, 90))),
        encode_line(ms_at(20, 0, 0, 200), depth_payload(ms_at(20, 0, 0, 190))),
    ]
    # Recorder flushes its stream writer each second but only closes on rotation.
    path.write_bytes(compress_frames([lines], close_last=False))
    stats = r.FileStats(path=path)
    records = list(r.iter_records(path, stats=stats))
    assert len(records) == 2
    assert stats.records == 2
    assert stats.unterminated_tail_frames == 1
    assert stats.corrupt_frames == 0
    assert stats.incomplete_lines == 0
    assert stats.bad_lines == 0


def test_truncated_tail_frame_is_tolerated(tmp_path):
    path = write_file(tmp_path, "2026-12-24", "BTCUSDT", "depth", 14, b"")
    line1 = encode_line(ms_at(14, 0, 0), depth_payload(ms_at(14, 0, 0) - 5))
    line2 = encode_line(ms_at(14, 0, 1), depth_payload(ms_at(14, 0, 1) - 5))
    second_frame = compress_frames([[line2]])
    path.write_bytes(compress_frames([[line1]]) + second_frame[:-5])
    stats = r.FileStats(path=path)
    records = list(r.iter_records(path, stats=stats))
    assert [rec.line_no for rec in records] == [1]
    assert stats.unterminated_tail_frames == 1
    assert stats.corrupt_frames == 0
    assert stats.incomplete_lines == 0
    assert stats.bad_lines == 0


def test_severely_truncated_single_frame_is_tolerated(tmp_path):
    path = write_file(tmp_path, "2026-12-24", "BTCUSDT", "depth", 14, b"")
    line1 = encode_line(ms_at(14, 0, 0), depth_payload(ms_at(14, 0, 0) - 5))
    line2 = encode_line(ms_at(14, 0, 1), depth_payload(ms_at(14, 0, 1) - 5))
    full = compress_frames([[line1, line2]])
    path.write_bytes(full[:-30])
    stats = r.scan_file(path)
    # A truncated block may decode nothing or partially; it must never crash.
    assert stats.records <= 2
    assert stats.bad_lines == 0
    assert stats.unterminated_tail_frames + stats.corrupt_frames >= 1
    assert stats.compressed_bytes == path.stat().st_size


def test_corrupt_trailing_frame_is_tolerated(tmp_path):
    path = write_file(tmp_path, "2026-12-24", "BTCUSDT", "depth", 14, b"")
    line1 = encode_line(ms_at(14, 0, 0), depth_payload(ms_at(14, 0, 0) - 5))
    valid = compress_frames([[line1]])
    path.write_bytes(valid + b"this is not a zstd frame")
    stats = r.FileStats(path=path)
    records = list(r.iter_records(path, stats=stats))
    assert len(records) == 1
    assert stats.records == 1
    assert stats.corrupt_frames == 1
    assert stats.error is not None


def test_malformed_lines_are_counted_and_skipped(tmp_path):
    path = write_file(tmp_path, "2026-12-24", "BTCUSDT", "depth", 14, b"")
    good1 = encode_line(ms_at(14, 0, 0), depth_payload(ms_at(14, 0, 0) - 5))
    malformed_json = f"{ms_at(14, 0, 1)} {{not-json\n".encode()
    missing_prefix = b"no-timestamp-prefix\n"
    wrong_event = encode_line(ms_at(14, 0, 2), {"e": "aggTrade", "E": ms_at(14, 0, 2)})
    missing_e = encode_line(
        ms_at(14, 0, 3), {key: value for key, value in depth_payload(0).items() if key != "E"}
    )
    symbol_mismatch = encode_line(
        ms_at(14, 0, 4), depth_payload(ms_at(14, 0, 4), "ETHUSDT")
    )
    good2 = encode_line(ms_at(14, 0, 5), depth_payload(ms_at(14, 0, 5) - 5))
    incomplete = f"{ms_at(14, 0, 6)} {{\"e\":\"depthUpdate\"".encode()
    payload = b"".join(
        [
            good1,
            malformed_json,
            missing_prefix,
            wrong_event,
            missing_e,
            symbol_mismatch,
            b"\n",
            good2,
            incomplete,
        ]
    )
    path.write_bytes(compress_frames([[payload]]))
    stats = r.FileStats(path=path)
    records = list(r.iter_records(path, stats=stats))
    assert [rec.recv_ms for rec in records] == [
        ms_at(14, 0, 0),
        ms_at(14, 0, 5),
    ]
    assert stats.records == 2
    # malformed, missing prefix, wrong event, missing E, symbol mismatch, blank line
    assert stats.bad_lines == 6
    assert stats.incomplete_lines == 1
    assert len(stats.bad_samples) == 3
    assert stats.error is not None


def test_validate_payload_shapes_all_streams():
    event_ms = ms_at(14, 0, 0)
    payloads = {
        "depth": depth_payload(event_ms),
        "agg_trades": agg_trade_payload(event_ms),
        "mark_price": mark_price_payload(event_ms),
        "liquidations": liquidation_payload(event_ms),
    }
    for stream, payload in payloads.items():
        assert r.validate_payload(stream, payload, "BTCUSDT") is None
        assert r.validate_payload(stream, payload, "ETHUSDT") is not None

    assert r.validate_payload("depth", "not a dict") is not None
    assert r.validate_payload("depth", {"e": "depthUpdate"}) is not None
    bad_levels = depth_payload(event_ms)
    bad_levels["b"] = [["1"]]
    assert r.validate_payload("depth", bad_levels) is not None

    bad_trade = agg_trade_payload(event_ms)
    bad_trade["m"] = "false"
    assert r.validate_payload("agg_trades", bad_trade) is not None
    missing_price = agg_trade_payload(event_ms)
    del missing_price["p"]
    assert r.validate_payload("agg_trades", missing_price) is not None

    bad_mark = mark_price_payload(event_ms)
    bad_mark["r"] = 0.0001
    assert r.validate_payload("mark_price", bad_mark) is not None
    bad_funding_time = mark_price_payload(event_ms)
    bad_funding_time["T"] = "later"
    assert r.validate_payload("mark_price", bad_funding_time) is not None

    bad_liq = liquidation_payload(event_ms)
    del bad_liq["o"]["s"]
    assert r.validate_payload("liquidations", bad_liq) is not None
    bad_side = liquidation_payload(event_ms)
    bad_side["o"]["S"] = "HOLD"
    assert r.validate_payload("liquidations", bad_side) is not None


def test_summary_counts_projection_and_missing_hours(tmp_path):
    depth14 = ms_at(14, 0, 0)
    depth16 = ms_at(16, 0, 0)
    write_stream_file(
        tmp_path,
        "2026-12-24",
        "BTCUSDT",
        "depth",
        14,
        [(depth14, depth_payload(depth14 - 20))],
    )
    write_stream_file(
        tmp_path,
        "2026-12-24",
        "BTCUSDT",
        "depth",
        16,
        [(depth16, depth_payload(depth16 - 20))],
    )
    write_stream_file(
        tmp_path,
        "2026-12-24",
        "BTCUSDT",
        "agg_trades",
        14,
        [
            (depth14 + 1000, agg_trade_payload(depth14 + 1000 - 30)),
            (depth14 + 2000, agg_trade_payload(depth14 + 2000 - 30)),
        ],
    )
    write_stream_file(
        tmp_path,
        "2026-12-24",
        "ETHUSDT",
        "depth",
        15,
        [(ms_at(15, 0, 0), depth_payload(ms_at(15, 0, 0) - 20, "ETHUSDT"))],
    )

    summary = r.build_summary(tmp_path)
    assert summary.dates == ["2026-12-24"]
    assert summary.symbols == ["BTCUSDT", "ETHUSDT"]
    assert summary.total.files == 4
    assert summary.total.records == 5
    assert summary.total.bad_lines == 0
    assert summary.total.corrupt_frames == 0
    assert summary.total.unterminated_tail_frames == 0
    assert summary.total.first_recv_ms == depth14
    assert summary.total.last_recv_ms == depth16
    assert summary.total.first_event_ms == depth14 - 20
    assert summary.total.last_event_ms == depth16 - 20
    assert summary.elapsed_hours == 2.0
    expected_compressed = summary.total.compressed_bytes
    expected_uncompressed = summary.total.uncompressed_bytes
    assert summary.projected_compressed_bytes_per_day == expected_compressed * 12
    assert summary.projected_uncompressed_bytes_per_day == expected_uncompressed * 12

    assert summary.date_hour_spans == {"2026-12-24": (14, 16)}
    # Observed global span for the date is hours 14..16.
    assert summary.missing_hours[("BTCUSDT", "depth")] == {"2026-12-24": [15]}
    assert summary.missing_hours[("BTCUSDT", "agg_trades")] == {
        "2026-12-24": [15, 16]
    }
    assert summary.missing_hours[("BTCUSDT", "liquidations")] == {
        "2026-12-24": [14, 15, 16]
    }
    assert ("ETHUSDT", "mark_price") in summary.missing_hours
    assert summary.slots[("BTCUSDT", "agg_trades")].records == 2
    assert summary.slots[("BTCUSDT", "liquidations")].files == 0
    assert summary.slots[("BTCUSDT", "depth")].first_recv_ms == depth14
    assert summary.slots[("BTCUSDT", "depth")].last_recv_ms == depth16
    latency = summary.slots[("BTCUSDT", "depth")].latency.summary()
    assert latency["count"] == 2
    assert latency["mean_ms"] == 20.0
    assert latency["p95_ms"] == 20.0

    as_dict = summary.to_dict()
    encoded = json.dumps(as_dict)
    assert "projected_compressed_bytes_per_day" in encoded
    assert as_dict["projection"]["elapsed_hours"] == 2.0
    assert as_dict["totals"]["records"] == 5
    assert as_dict["symbols_detail"]["BTCUSDT"]["depth"]["missing_hours"] == {
        "2026-12-24": [15]
    }

    text = r.format_summary(summary)
    assert "PROJECTION" in text
    assert "elapsed covered window" in text
    assert "BTCUSDT/depth: 2026-12-24: 15" in text
    assert "unterminated tail frames: 0" in text


def test_scan_file_counts_hour_rotation_files_separately(tmp_path):
    first = write_stream_file(
        tmp_path,
        "2026-12-24",
        "BTCUSDT",
        "mark_price",
        14,
        [(ms_at(14, 0, 1), mark_price_payload(ms_at(14, 0, 0)))],
    )
    second = write_stream_file(
        tmp_path,
        "2026-12-24",
        "BTCUSDT",
        "mark_price",
        15,
        [(ms_at(15, 0, 1), mark_price_payload(ms_at(15, 0, 0)))],
    )
    stats14 = r.scan_file(first)
    stats15 = r.scan_file(second)
    assert stats14.hour == 14
    assert stats15.hour == 15
    assert stats14.records == stats15.records == 1
    summary = r.build_summary(tmp_path)
    slot = summary.slots[("BTCUSDT", "mark_price")]
    assert slot.files == 2
    assert slot.records == 2
    assert slot.hours_by_date == {"2026-12-24": {14, 15}}
    assert ("BTCUSDT", "mark_price") not in summary.missing_hours


def test_summary_empty_directory_and_cli(tmp_path, capsys):
    summary = r.build_summary(tmp_path)
    assert summary.total.files == 0
    assert summary.total.records == 0
    assert summary.elapsed_hours == 0.0
    assert summary.projected_compressed_bytes_per_day is None
    text = r.format_summary(summary)
    assert "none" in text
    assert "PROJECTION" in text

    recv = ms_at(14, 0, 0)
    write_stream_file(
        tmp_path,
        "2026-12-24",
        "BTCUSDT",
        "depth",
        14,
        [(recv, depth_payload(recv - 10))],
    )
    assert r.main(["summary", "--dir", str(tmp_path), "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["totals"]["records"] == 1
    assert r.main(["summary", "--dir", str(tmp_path)]) == 0
    assert "Futures data summary" in capsys.readouterr().out
    assert r.main(["summary", "--dir", str(tmp_path / "missing")]) == 2
    capsys.readouterr()


def test_iter_records_unknown_stream_raises(tmp_path):
    path = tmp_path / "weird.bin"
    path.write_bytes(b"")
    with pytest.raises(ValueError, match="stream"):
        list(r.iter_records(path))
