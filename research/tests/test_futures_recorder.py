"""Checks for the public futures market-data recorder (no network needed)."""

from __future__ import annotations

import json
from datetime import UTC, datetime

import pytest
import zstandard as zstd

import futures_recorder as r


def write_config(tmp_path, **overrides):
    values = {
        "symbols": ["BTCUSDT", "ETHUSDT"],
        "depth_levels": 10,
        "depth_speed_ms": 100,
        "mark_price_speed": "1s",
        "public_ws_base": "wss://example.test/public",
        "market_ws_base": "wss://example.test/market",
        "flush_seconds": 1.0,
        "status_seconds": 5.0,
        "min_free_gb": 50.0,
        **overrides,
    }
    lines = []
    for key, value in values.items():
        if isinstance(value, list):
            rendered = "[" + ", ".join(json.dumps(v) for v in value) + "]"
        elif isinstance(value, str):
            rendered = json.dumps(value)
        else:
            rendered = str(value)
        lines.append(f"{key} = {rendered}")
    path = tmp_path / "recorder.toml"
    path.write_text("\n".join(lines) + "\n")
    return path


def test_config_load_and_urls(tmp_path):
    cfg = r.Config.load(write_config(tmp_path))
    assert cfg.symbols == ("BTCUSDT", "ETHUSDT")
    assert cfg.depth_levels == 10
    assert "btcusdt@depth10@100ms" in cfg.public_url()
    assert "ethusdt@depth10@100ms" in cfg.public_url()
    market = cfg.market_url()
    assert "!forceOrder@arr" in market
    assert "btcusdt@aggTrade" in market
    assert "ethusdt@markPrice@1s" in market
    assert market.startswith("wss://example.test/market/stream?streams=")


def test_config_rejects_bad_values(tmp_path):
    with pytest.raises(ValueError, match="non-empty"):
        r.Config.load(write_config(tmp_path, symbols=[]))
    with pytest.raises(ValueError, match="depth_levels"):
        r.Config.load(write_config(tmp_path, depth_levels=7))
    with pytest.raises(ValueError, match="duplicate"):
        r.Config.load(write_config(tmp_path, symbols=["BTCUSDT", "btcusdt"]))
    with pytest.raises(ValueError, match="wss://"):
        r.Config.load(write_config(tmp_path, public_ws_base="ws://example.test"))
    with pytest.raises(ValueError, match="retention_days"):
        r.Config.load(write_config(tmp_path, retention_days=-1))
    with pytest.raises(ValueError, match="max_total_gb"):
        r.Config.load(write_config(tmp_path, max_total_gb=-1))


def test_config_loads_retention(tmp_path):
    cfg = r.Config.load(write_config(tmp_path, retention_days=180.0, max_total_gb=150.0))
    assert cfg.retention_days == 180.0
    assert cfg.max_total_gb == 150.0


def test_classify_message_routes_and_filters():
    symbols = {"BTCUSDT", "ETHUSDT"}
    assert r.classify_message(
        "btcusdt@depth10@100ms", {"e": "depthUpdate"}, symbols
    ) == ("BTCUSDT", "depth")
    assert r.classify_message(
        "btcusdt@aggTrade", {"e": "aggTrade"}, symbols
    ) == ("BTCUSDT", "agg_trades")
    assert r.classify_message(
        "ethusdt@markPrice@1s", {"e": "markPriceUpdate"}, symbols
    ) == ("ETHUSDT", "mark_price")
    assert r.classify_message(
        "!forceOrder@arr", {"e": "forceOrder", "o": {"s": "ETHUSDT"}}, symbols
    ) == ("ETHUSDT", "liquidations")
    assert (
        r.classify_message(
            "!forceOrder@arr", {"e": "forceOrder", "o": {"s": "SOLUSDT"}}, symbols
        )
        is None
    )
    assert r.classify_message("solusdt@aggTrade", {"e": "aggTrade"}, symbols) is None
    assert r.classify_message("btcusdt@bookTicker", {"e": "bookTicker"}, symbols) is None


def test_record_writer_writes_zstd_lines_and_rotates_by_hour(tmp_path):
    writer = r.RecordWriter(tmp_path)
    first_ms = int(datetime(2026, 12, 24, 14, 0, tzinfo=UTC).timestamp() * 1000)
    second_ms = int(datetime(2026, 12, 24, 15, 0, tzinfo=UTC).timestamp() * 1000)
    payload = {"e": "depthUpdate", "b": [["1", "2"]]}
    size = writer.write(first_ms, "BTCUSDT", "depth", payload)
    writer.write(first_ms + 100, "BTCUSDT", "depth", {"e": "depthUpdate", "x": 2})
    writer.write(second_ms, "BTCUSDT", "depth", payload)
    writer.write(first_ms, "ETHUSDT", "agg_trades", {"e": "aggTrade", "p": "1"})
    assert size > len(json.dumps(payload))
    writer.flush_all()
    writer.close_all()
    files = sorted(p.relative_to(tmp_path).as_posix() for p in tmp_path.rglob("*.jsonl.zst"))
    assert files == [
        "2026-12-24/BTCUSDT/depth-14.jsonl.zst",
        "2026-12-24/BTCUSDT/depth-15.jsonl.zst",
        "2026-12-24/ETHUSDT/agg_trades-14.jsonl.zst",
    ]
    with open(tmp_path / files[0], "rb") as handle:
        text = zstd.ZstdDecompressor().stream_reader(handle).read().decode()
    lines = text.splitlines()
    assert len(lines) == 2
    prefix, body = lines[0].split(" ", 1)
    assert int(prefix) == first_ms
    assert json.loads(body) == payload


def test_recorder_routes_messages_and_writes_status(tmp_path):
    cfg = r.Config.load(write_config(tmp_path, symbols=["BTCUSDT", "ETHUSDT"]))
    out = tmp_path / "out"
    recorder = r.Recorder(cfg, out)
    out.mkdir(parents=True)
    recorder.handle_raw(
        json.dumps(
            {
                "stream": "btcusdt@depth10@100ms",
                "data": {"e": "depthUpdate", "b": []},
            }
        )
    )
    recorder.handle_raw(
        json.dumps(
            {
                "stream": "!forceOrder@arr",
                "data": {"e": "forceOrder", "o": {"s": "ETHUSDT", "q": "1"}},
            }
        )
    )
    recorder.handle_raw(
        json.dumps(
            {
                "stream": "solusdt@aggTrade",
                "data": {"e": "aggTrade", "s": "SOLUSDT"},
            }
        )
    )
    recorder.handle_raw("{bad json")
    recorder.writer.close_all()
    recorder.write_status()
    assert recorder.stats["depth"]["messages"] == 1
    assert recorder.stats["liquidations"]["messages"] == 1
    assert recorder.stats["agg_trades"]["messages"] == 0
    assert recorder.ignored == 1
    assert recorder.bad_json == 1
    status = json.loads((out / "status.json").read_text())
    assert status["service"] == "futures_recorder"
    assert status["symbols"] == ["BTCUSDT", "ETHUSDT"]
    assert status["stats"]["depth"]["messages"] == 1
    assert status["disk_free_bytes"] > 0
    assert status["retention"] == {
        "days": 0.0,
        "max_total_bytes": 0,
        "pruned_files": 0,
        "pruned_bytes": 0,
        "last_prune_at": None,
    }
    assert recorder.last_msg_ms is not None


def _put_data(out, rel: str, size: int):
    path = out / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b"x" * size)
    return path


def test_prune_retention_age_cap_and_status(tmp_path):
    out = tmp_path / "out"
    out.mkdir()
    old = _put_data(out, "2026-06-01/BTCUSDT/depth-10.jsonl.zst", 100)
    mid = _put_data(out, "2026-12-25/BTCUSDT/depth-10.jsonl.zst", 60)
    newer = _put_data(out, "2026-12-25/ETHUSDT/agg_trades-11.jsonl.zst", 60)
    status = out / "status.json"
    status.write_text("{}")
    cfg = r.Config(
        symbols=("BTCUSDT", "ETHUSDT"),
        retention_days=180.0,
        max_total_gb=100 / 1_000_000_000,
    )
    recorder = r.Recorder(cfg, out)
    now = datetime(2026, 12, 25, 12, 0, tzinfo=UTC)
    result = recorder.prune_retention(now=now)
    assert result == {"files": 2, "bytes": 160}
    assert not old.exists() and not mid.exists()
    assert newer.exists() and status.exists()
    assert not old.parent.exists()
    assert (recorder.pruned_files, recorder.pruned_bytes) == (2, 160)
    recorder.write_status()
    retention = json.loads(status.read_text())["retention"]
    assert retention["days"] == 180.0
    assert retention["max_total_bytes"] == 100
    assert retention["pruned_files"] == 2
    assert retention["pruned_bytes"] == 160
    assert retention["last_prune_at"] == now.isoformat()


def test_prune_retention_protects_open_hour_file(tmp_path):
    out = tmp_path / "out"
    out.mkdir()
    cfg = r.Config(symbols=("BTCUSDT",), retention_days=180.0)
    recorder = r.Recorder(cfg, out)
    old_ms = int(datetime(2026, 6, 1, 10, 30, tzinfo=UTC).timestamp() * 1000)
    recorder.writer.write(old_ms, "BTCUSDT", "depth", {"e": "depthUpdate"})
    recorder.writer.flush_all()
    open_path = next(iter(recorder.writer.files.values())).path
    now = datetime(2026, 12, 25, 12, 0, tzinfo=UTC)
    assert recorder.prune_retention(now=now) == {"files": 0, "bytes": 0}
    assert open_path.exists()
    recorder.writer.close_all()
    result = recorder.prune_retention(now=now)
    assert result["files"] == 1 and result["bytes"] > 0
    assert not open_path.exists()
