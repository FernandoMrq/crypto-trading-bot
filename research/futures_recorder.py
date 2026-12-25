"""Record public Binance USD-M futures market data to compressed JSONL.

Protocol written before the first recording: ``.docs/research/daytrade-data.md``.
Public market streams only: no API key, no account, no order, no new model. The recorder
writes under one output directory (``/mnt/dados/cryptobot/futures`` on this machine), never
touches the sealed 2024-2025 period and stops itself when free space is low.

Usage:
    uv run python futures_recorder.py --config ../config/futures-recorder.toml \
        --out /mnt/dados/cryptobot/futures --duration-sec 86400
"""

from __future__ import annotations

import argparse
import asyncio
import json
import math
import os
import shutil
import signal
import sys
import time
import tomllib
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any

import websockets
import zstandard as zstd

DEFAULT_PUBLIC_BASE = "wss://fstream.binance.com/public"
DEFAULT_MARKET_BASE = "wss://fstream.binance.com/market"
DEPTH_LEVELS = (5, 10, 20)
STREAM_LABELS = ("depth", "agg_trades", "mark_price", "liquidations")


@dataclass(frozen=True)
class Config:
    symbols: tuple[str, ...]
    depth_levels: int = 10
    depth_speed_ms: int = 100
    mark_price_speed: str = "1s"
    public_ws_base: str = DEFAULT_PUBLIC_BASE
    market_ws_base: str = DEFAULT_MARKET_BASE
    flush_seconds: float = 1.0
    status_seconds: float = 5.0
    min_free_gb: float = 50.0
    retention_days: float = 0.0
    max_total_gb: float = 0.0

    @classmethod
    def load(cls, path: Path) -> Config:
        raw = tomllib.loads(path.read_text())
        symbols = raw.get("symbols")
        if not isinstance(symbols, list) or not symbols:
            raise ValueError("symbols must be a non-empty list")
        clean: list[str] = []
        for symbol in symbols:
            if not isinstance(symbol, str):
                raise ValueError(f"invalid symbol {symbol!r}")
            value = symbol.upper()
            if not value.isalnum() or not (3 <= len(value) <= 20):
                raise ValueError(f"invalid symbol {symbol!r}")
            if value in clean:
                raise ValueError(f"duplicate symbol {value}")
            clean.append(value)
        depth_levels = int(raw.get("depth_levels", 10))
        if depth_levels not in DEPTH_LEVELS:
            raise ValueError(f"depth_levels must be one of {DEPTH_LEVELS}")
        depth_speed_ms = int(raw.get("depth_speed_ms", 100))
        if depth_speed_ms <= 0:
            raise ValueError("depth_speed_ms must be positive")
        mark_speed = str(raw.get("mark_price_speed", "1s"))
        public_base = str(raw.get("public_ws_base", DEFAULT_PUBLIC_BASE)).rstrip("/")
        market_base = str(raw.get("market_ws_base", DEFAULT_MARKET_BASE)).rstrip("/")
        if not public_base.startswith("wss://") or not market_base.startswith("wss://"):
            raise ValueError("websocket bases must start with wss://")
        retention_days = float(raw.get("retention_days", 0.0))
        max_total_gb = float(raw.get("max_total_gb", 0.0))
        if not math.isfinite(retention_days) or retention_days < 0:
            raise ValueError("retention_days must be finite and non-negative")
        if not math.isfinite(max_total_gb) or max_total_gb < 0:
            raise ValueError("max_total_gb must be finite and non-negative")
        return cls(
            symbols=tuple(clean),
            depth_levels=depth_levels,
            depth_speed_ms=depth_speed_ms,
            mark_price_speed=mark_speed,
            public_ws_base=public_base,
            market_ws_base=market_base,
            flush_seconds=float(raw.get("flush_seconds", 1.0)),
            status_seconds=float(raw.get("status_seconds", 5.0)),
            min_free_gb=float(raw.get("min_free_gb", 50.0)),
            retention_days=retention_days,
            max_total_gb=max_total_gb,
        )

    def public_url(self) -> str:
        streams = [
            f"{symbol.lower()}@depth{self.depth_levels}@{self.depth_speed_ms}ms"
            for symbol in self.symbols
        ]
        return f"{self.public_ws_base}/stream?streams={'/'.join(streams)}"

    def market_url(self) -> str:
        suffix = f"@{self.mark_price_speed}" if self.mark_price_speed else ""
        streams = ["!forceOrder@arr"]
        for symbol in self.symbols:
            low = symbol.lower()
            streams.extend([f"{low}@aggTrade", f"{low}@markPrice{suffix}"])
        return f"{self.market_ws_base}/stream?streams={'/'.join(streams)}"


def classify_message(
    stream: str, data: dict[str, Any], symbols: set[str]
) -> tuple[str, str] | None:
    """Route one combined-stream payload to ``(symbol, stream_label)`` or ``None``."""
    event = data.get("e")
    if stream == "!forceOrder@arr" or event == "forceOrder":
        order = data.get("o")
        if not isinstance(order, dict):
            return None
        symbol = str(order.get("s", "")).upper()
        if symbol not in symbols:
            return None
        return symbol, "liquidations"
    symbol_part, _, suffix = stream.partition("@")
    symbol = symbol_part.upper()
    if symbol not in symbols:
        return None
    if suffix.startswith("depth"):
        label = "depth"
    elif suffix == "aggTrade":
        label = "agg_trades"
    elif suffix.startswith("markPrice"):
        label = "mark_price"
    elif suffix == "forceOrder":
        label = "liquidations"
    else:
        return None
    return symbol, label


@dataclass
class _OpenFile:
    key: tuple[str, str]
    path: Path
    raw: Any
    writer: Any
    lines: int = 0
    bytes_in: int = 0


@dataclass
class RecordWriter:
    out_dir: Path
    level: int = 3
    files: dict[tuple[str, str], _OpenFile] = field(default_factory=dict)

    def write(
        self, recv_ms: int, symbol: str, label: str, data: dict[str, Any]
    ) -> int:
        payload = json.dumps(data, separators=(",", ":"), ensure_ascii=False).encode()
        line = f"{recv_ms} ".encode() + payload + b"\n"
        stamp = datetime.fromtimestamp(recv_ms / 1000, UTC)
        date_str = stamp.strftime("%Y-%m-%d")
        hour_str = stamp.strftime("%H")
        key = (date_str, hour_str)
        slot = (symbol, label)
        current = self.files.get(slot)
        if current is None or current.key != key:
            if current is not None:
                self._close(current)
            path = self.out_dir / date_str / symbol / f"{label}-{hour_str}.jsonl.zst"
            path.parent.mkdir(parents=True, exist_ok=True)
            raw = path.open("ab")
            compressor = zstd.ZstdCompressor(level=self.level)
            writer = compressor.stream_writer(raw, closefd=False)
            current = _OpenFile(key=key, path=path, raw=raw, writer=writer)
            self.files[slot] = current
        current.writer.write(line)
        current.lines += 1
        current.bytes_in += len(line)
        return len(line)

    def flush_all(self) -> None:
        for open_file in self.files.values():
            open_file.writer.flush()

    def close_all(self) -> None:
        for open_file in list(self.files.values()):
            self._close(open_file)
        self.files.clear()

    @staticmethod
    def _close(open_file: _OpenFile) -> None:
        open_file.writer.close()
        open_file.raw.close()


class Recorder:
    def __init__(
        self,
        config: Config,
        out_dir: Path,
        duration_sec: float = 0.0,
        min_free_gb: float | None = None,
    ) -> None:
        self.config = config
        self.out_dir = out_dir
        self.duration_sec = duration_sec
        self.min_free_bytes = int(
            (config.min_free_gb if min_free_gb is None else min_free_gb) * 1_000_000_000
        )
        self.max_total_bytes = int(config.max_total_gb * 1_000_000_000)
        self.writer = RecordWriter(out_dir)
        self.stop = asyncio.Event()
        self.symbols = set(config.symbols)
        self.started_ms = int(time.time() * 1000)
        self.last_msg_ms: int | None = None
        self.pruned_files = 0
        self.pruned_bytes = 0
        self.last_prune_at: str | None = None
        self.stats: dict[str, dict[str, int]] = {
            label: {"messages": 0, "bytes": 0} for label in STREAM_LABELS
        }
        self.ignored = 0
        self.bad_json = 0
        self.connections: dict[str, dict[str, Any]] = {
            "public_depth": {
                "base": config.public_ws_base,
                "connected": False,
                "connects": 0,
                "errors": 0,
                "last_error": None,
                "last_connect_ms": None,
            },
            "market": {
                "base": config.market_ws_base,
                "connected": False,
                "connects": 0,
                "errors": 0,
                "last_error": None,
                "last_connect_ms": None,
            },
        }
        self.timed_out = False

    def status_payload(self) -> dict[str, Any]:
        free = shutil.disk_usage(self.out_dir).free
        return {
            "service": "futures_recorder",
            "started_at": datetime.fromtimestamp(
                self.started_ms / 1000, UTC
            ).isoformat(),
            "now": datetime.now(UTC).isoformat(),
            "out_dir": str(self.out_dir),
            "symbols": list(self.config.symbols),
            "depth_levels": self.config.depth_levels,
            "depth_speed_ms": self.config.depth_speed_ms,
            "mark_price_speed": self.config.mark_price_speed,
            "duration_sec": self.duration_sec,
            "last_msg_ms": self.last_msg_ms,
            "stats": self.stats,
            "ignored": self.ignored,
            "bad_json": self.bad_json,
            "connections": self.connections,
            "disk_free_bytes": free,
            "min_free_bytes": self.min_free_bytes,
            "retention": {
                "days": self.config.retention_days,
                "max_total_bytes": self.max_total_bytes,
                "pruned_files": self.pruned_files,
                "pruned_bytes": self.pruned_bytes,
                "last_prune_at": self.last_prune_at,
            },
        }

    def _data_files(self) -> list[tuple[datetime, Path, int]]:
        """Completed or open hourly data files, ordered oldest hour first."""
        out = self.out_dir.resolve()
        found: list[tuple[datetime, Path, int]] = []
        if not self.out_dir.exists():
            return found
        for path in self.out_dir.rglob("*.jsonl.zst"):
            if path.is_symlink() or not path.is_file():
                continue
            try:
                rel = path.relative_to(self.out_dir)
                if not path.resolve().is_relative_to(out) or len(rel.parts) != 3:
                    continue
                date_str, _symbol, filename = rel.parts
                label, sep, hour_str = filename.removesuffix(".jsonl.zst").rpartition("-")
                if label not in STREAM_LABELS or not sep or not hour_str.isdigit():
                    continue
                hour = int(hour_str)
                if not 0 <= hour < 24:
                    continue
                day = datetime.strptime(date_str, "%Y-%m-%d").replace(tzinfo=UTC)
                size = path.stat().st_size
            except (OSError, ValueError):
                continue
            found.append((day + timedelta(hours=hour + 1), path, size))
        found.sort(key=lambda item: (item[0], str(item[1])))
        return found

    def prune_retention(self, now: datetime | None = None) -> dict[str, int]:
        """Drop old or over-cap hourly files, never an open file or non-data file."""
        now = datetime.now(UTC) if now is None else now
        files = self._data_files()
        protected = {open_file.path.resolve() for open_file in self.writer.files.values()}
        deleted: set[Path] = set()
        removed_files = 0
        removed_bytes = 0
        removed_paths: set[Path] = set()

        def remove(path: Path, size: int) -> bool:
            nonlocal removed_files, removed_bytes
            resolved = path.resolve()
            if resolved in protected or resolved in deleted:
                return False
            try:
                path.unlink()
            except FileNotFoundError:
                return False
            except OSError as exc:
                print(
                    f"[{datetime.now(UTC).isoformat()}] retention skip {path}: {exc}",
                    flush=True,
                )
                return False
            deleted.add(resolved)
            removed_files += 1
            removed_bytes += size
            removed_paths.add(path)
            return True

        if self.config.retention_days > 0:
            cutoff = now - timedelta(days=self.config.retention_days)
            for hour_end, path, size in files:
                if hour_end <= cutoff:
                    remove(path, size)

        if self.max_total_bytes > 0:
            remaining = sum(size for _, _, size in files) - removed_bytes
            for _hour_end, path, size in files:
                if remaining <= self.max_total_bytes:
                    break
                if path.resolve() in deleted:
                    continue
                if remove(path, size):
                    remaining -= size

        out = self.out_dir.resolve()
        directories = {path.parent for path in removed_paths} | {
            path.parent.parent for path in removed_paths
        }
        for directory in sorted(directories, key=lambda p: len(p.parts), reverse=True):
            resolved = directory.resolve()
            if resolved.is_relative_to(out) and resolved != out:
                try:
                    directory.rmdir()
                except OSError:
                    pass

        self.pruned_files += removed_files
        self.pruned_bytes += removed_bytes
        self.last_prune_at = now.isoformat()
        return {"files": removed_files, "bytes": removed_bytes}

    def write_status(self) -> None:
        path = self.out_dir / "status.json"
        tmp = self.out_dir / "status.json.tmp"
        path.parent.mkdir(parents=True, exist_ok=True)
        tmp.write_text(json.dumps(self.status_payload(), indent=2))
        os.replace(tmp, path)

    def handle_raw(self, raw: str | bytes) -> None:
        recv_ms = int(time.time() * 1000)
        try:
            obj = json.loads(raw)
        except (ValueError, TypeError):
            self.bad_json += 1
            return
        if not isinstance(obj, dict):
            self.bad_json += 1
            return
        stream = str(obj.get("stream", ""))
        data = obj.get("data")
        if not isinstance(data, dict):
            self.bad_json += 1
            return
        routed = classify_message(stream, data, self.symbols)
        if routed is None:
            self.ignored += 1
            return
        symbol, label = routed
        size = self.writer.write(recv_ms, symbol, label, data)
        self.stats[label]["messages"] += 1
        self.stats[label]["bytes"] += size
        self.last_msg_ms = recv_ms

    async def _connection_loop(self, name: str, url: str) -> None:
        state = self.connections[name]
        failures = 0
        while not self.stop.is_set():
            try:
                async with websockets.connect(
                    url,
                    ping_interval=20,
                    ping_timeout=20,
                    close_timeout=5,
                    max_queue=2048,
                    compression=None,
                ) as ws:
                    state["connected"] = True
                    state["connects"] += 1
                    state["last_connect_ms"] = int(time.time() * 1000)
                    failures = 0
                    print(
                        f"[{datetime.now(UTC).isoformat()}] {name} connected",
                        flush=True,
                    )
                    while not self.stop.is_set():
                        try:
                            raw = await asyncio.wait_for(ws.recv(), timeout=45)
                        except TimeoutError as exc:
                            raise ConnectionError("no message for 45 s") from exc
                        self.handle_raw(raw)
            except asyncio.CancelledError:
                raise
            except Exception as exc:
                state["errors"] += 1
                state["last_error"] = f"{type(exc).__name__}: {exc}"
                print(
                    f"[{datetime.now(UTC).isoformat()}] {name} error: "
                    f"{state['last_error']}",
                    flush=True,
                )
            finally:
                state["connected"] = False
            if self.stop.is_set():
                break
            delay = min(30.0, 1.0 * (2 ** min(failures, 5)))
            failures += 1
            try:
                await asyncio.wait_for(self.stop.wait(), timeout=delay)
            except TimeoutError:
                continue

    async def _maintenance_loop(self) -> None:
        last_status = 0.0
        last_prune = time.monotonic()
        tick = max(0.2, min(self.config.flush_seconds, 1.0))
        while not self.stop.is_set():
            try:
                await asyncio.wait_for(self.stop.wait(), timeout=tick)
            except TimeoutError:
                pass
            self.writer.flush_all()
            now = time.monotonic()
            if now - last_status >= self.config.status_seconds:
                self.write_status()
                last_status = now
                free = shutil.disk_usage(self.out_dir).free
                if free < self.min_free_bytes:
                    print(
                        f"[{datetime.now(UTC).isoformat()}] low disk free={free} "
                        f"< {self.min_free_bytes}; stopping",
                        flush=True,
                    )
                    self.stop.set()
            if now - last_prune >= 300.0:
                try:
                    removed = self.prune_retention()
                    if removed["files"]:
                        print(
                            f"[{datetime.now(UTC).isoformat()}] retention removed "
                            f"{removed['files']} files / {removed['bytes']} bytes",
                            flush=True,
                        )
                except OSError as exc:
                    print(
                        f"[{datetime.now(UTC).isoformat()}] retention error: {exc}",
                        flush=True,
                    )
                last_prune = now

    async def _timer(self) -> None:
        if self.duration_sec <= 0:
            return
        try:
            await asyncio.wait_for(self.stop.wait(), timeout=self.duration_sec)
        except TimeoutError:
            self.timed_out = True
            self.stop.set()

    async def run(self) -> None:
        self.out_dir.mkdir(parents=True, exist_ok=True)
        try:
            removed = self.prune_retention()
            if removed["files"]:
                print(
                    f"[{datetime.now(UTC).isoformat()}] retention removed "
                    f"{removed['files']} files / {removed['bytes']} bytes",
                    flush=True,
                )
        except OSError as exc:
            print(
                f"[{datetime.now(UTC).isoformat()}] retention error: {exc}",
                flush=True,
            )
        print(
            f"[{datetime.now(UTC).isoformat()}] recording {len(self.symbols)} symbols "
            f"to {self.out_dir} (retention_days={self.config.retention_days}, "
            f"max_total_bytes={self.max_total_bytes})",
            flush=True,
        )
        tasks = [
            asyncio.create_task(
                self._connection_loop("public_depth", self.config.public_url())
            ),
            asyncio.create_task(self._connection_loop("market", self.config.market_url())),
            asyncio.create_task(self._maintenance_loop()),
            asyncio.create_task(self._timer()),
        ]
        try:
            await self.stop.wait()
        finally:
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
            self.writer.close_all()
            self.write_status()
            summary = self.status_payload()
            print(
                f"[{datetime.now(UTC).isoformat()}] stopped "
                f"timed_out={self.timed_out} stats={summary['stats']} "
                f"free={summary['disk_free_bytes']}",
                flush=True,
            )

    def request_stop(self) -> None:
        self.stop.set()


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--config",
        type=Path,
        default=Path("config/futures-recorder.toml"),
        help="recorder TOML config",
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=Path("/mnt/dados/cryptobot/futures"),
        help="output directory",
    )
    parser.add_argument(
        "--duration-sec",
        type=float,
        default=0.0,
        help="stop after this many seconds; 0 runs until signalled",
    )
    parser.add_argument(
        "--min-free-gb",
        type=float,
        default=None,
        help="override config min_free_gb disk guard",
    )
    return parser.parse_args(argv)


async def async_main(args: argparse.Namespace) -> int:
    config = Config.load(args.config)
    recorder = Recorder(
        config,
        args.out,
        duration_sec=args.duration_sec,
        min_free_gb=args.min_free_gb,
    )
    loop = asyncio.get_running_loop()
    for sig in (signal.SIGINT, signal.SIGTERM):
        try:
            loop.add_signal_handler(sig, recorder.request_stop)
        except NotImplementedError:
            pass
    await recorder.run()
    return 0


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    try:
        return asyncio.run(async_main(args))
    except KeyboardInterrupt:
        return 0


if __name__ == "__main__":
    sys.exit(main())
