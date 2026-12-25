"""Alert-only disk/health watch for the continuous futures recorder.

Run periodically by ``cryptobot-futures-space-watch.timer``. It reads the recorder's
``status.json`` (no writes to the data directory) and alerts through the journal, a
local state/log file and ``notify-send`` when free space, retention, or status freshness
is outside the configured guard. The recorder itself still stops below its hard min-free
guard and prunes by its retention policy.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import time
from datetime import UTC, datetime
from pathlib import Path

DEFAULT_STATUS = Path("/mnt/dados/cryptobot/futures/status.json")
DEFAULT_STATE = Path.home() / ".local/state/cryptobot/futures-space-watch.json"
DEFAULT_WARN_FREE_GB = 100.0
DEFAULT_MAX_STATUS_AGE_S = 60.0
DEFAULT_MAX_MSG_AGE_MS = 120_000
DEFAULT_COOLDOWN_S = 1800.0
REQUIRED_RETENTION_DAYS = 180.0
REQUIRED_MAX_TOTAL_BYTES = 150_000_000_000


def evaluate(status: dict | None, *, now_ms: int, warn_free_bytes: int, max_status_age_s: float,
             max_msg_age_ms: int) -> list[str]:
    if not isinstance(status, dict):
        return ["status.json ausente ou ilegivel"]
    issues: list[str] = []
    if status.get("service") != "futures_recorder":
        issues.append(f"servico inesperado: {status.get('service')!r}")
    if status.get("duration_sec") != 0:
        issues.append("duration_sec != 0 (recorder nao esta em modo continuo)")
    try:
        status_ms = int(datetime.fromisoformat(str(status.get("now"))).timestamp() * 1000)
    except (TypeError, ValueError):
        status_ms = -1
    if status_ms < 0 or now_ms - status_ms > max_status_age_s * 1000:
        issues.append("status desatualizado/recorder parado")
    free = status.get("disk_free_bytes")
    if not isinstance(free, int):
        issues.append("disk_free_bytes ausente")
    elif free < warn_free_bytes:
        issues.append(f"espaco livre baixo: {free / 1e9:.1f} GB (< {warn_free_bytes / 1e9:.1f} GB)")
    retention = status.get("retention")
    if not isinstance(retention, dict):
        issues.append("retencao ausente no status")
    else:
        if retention.get("days") != REQUIRED_RETENTION_DAYS:
            issues.append("retencao_dias != 180")
        if retention.get("max_total_bytes") != REQUIRED_MAX_TOTAL_BYTES:
            issues.append("retencao_max_total_bytes != 150 GB")
    last_msg = status.get("last_msg_ms")
    if not isinstance(last_msg, int):
        issues.append("sem mensagens recebidas ainda")
    elif now_ms - last_msg > max_msg_age_ms:
        issues.append(f"sem mensagens ha {int((now_ms - last_msg) / 1000)} s")
    return issues


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--status", type=Path, default=DEFAULT_STATUS)
    parser.add_argument("--state", type=Path, default=DEFAULT_STATE)
    parser.add_argument("--warn-free-gb", type=float, default=DEFAULT_WARN_FREE_GB)
    parser.add_argument("--max-status-age-s", type=float, default=DEFAULT_MAX_STATUS_AGE_S)
    parser.add_argument("--max-msg-age-ms", type=int, default=DEFAULT_MAX_MSG_AGE_MS)
    parser.add_argument("--cooldown-s", type=float, default=DEFAULT_COOLDOWN_S)
    parser.add_argument("--notify", action=argparse.BooleanOptionalAction, default=True)
    args = parser.parse_args(argv)

    now_ms = int(time.time() * 1000)
    status: dict | None = None
    try:
        status = json.loads(args.status.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        pass
    issues = evaluate(
        status,
        now_ms=now_ms,
        warn_free_bytes=int(args.warn_free_gb * 1_000_000_000),
        max_status_age_s=args.max_status_age_s,
        max_msg_age_ms=args.max_msg_age_ms,
    )
    state: dict = {}
    try:
        if args.state.exists():
            loaded = json.loads(args.state.read_text(encoding="utf-8"))
            if isinstance(loaded, dict):
                state = loaded
    except (OSError, json.JSONDecodeError):
        pass
    summary = {
        "checked_at": datetime.fromtimestamp(now_ms / 1000, UTC).isoformat(),
        "healthy": not issues,
        "issues": issues,
        "disk_free_bytes": None if not isinstance(status, dict) else status.get("disk_free_bytes"),
        "retention": None if not isinstance(status, dict) else status.get("retention"),
    }
    if issues:
        last_alert = state.get("last_alert_ms", 0)
        if now_ms - last_alert >= args.cooldown_s * 1000:
            state["last_alert_ms"] = now_ms
            message = "Futuros cryptobot: " + "; ".join(issues)
            print(f"[{summary['checked_at']}] ALERT {message}", flush=True)
            args.state.parent.mkdir(parents=True, exist_ok=True)
            with (args.state.parent / "futures-space-watch.log").open("a", encoding="utf-8") as log:
                log.write(f"{summary['checked_at']} ALERT {message}\n")
            if (
                args.notify
                and shutil.which("notify-send")
                and os.environ.get("DBUS_SESSION_BUS_ADDRESS")
            ):
                try:
                    subprocess.run(
                        ["notify-send", "-u", "critical", "Cryptobot futuros", message],
                        check=False,
                        timeout=5,
                    )
                except (OSError, subprocess.SubprocessError):
                    pass
    else:
        print(json.dumps({"healthy": True, "checked_at": summary["checked_at"],
                          "disk_free_bytes": summary["disk_free_bytes"]}))
    state["last_check"] = summary
    args.state.parent.mkdir(parents=True, exist_ok=True)
    tmp = args.state.with_suffix(".tmp")
    tmp.write_text(json.dumps(state, indent=2) + "\n", encoding="utf-8")
    os.replace(tmp, args.state)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
