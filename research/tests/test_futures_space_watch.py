"""Offline tests for the futures space/health watch (no network, no data writes)."""

from __future__ import annotations

import json
from datetime import UTC, datetime

import futures_space_watch as w


def status(**overrides):
    now_ms = int(datetime(2026, 12, 25, 15, 0, tzinfo=UTC).timestamp() * 1000)
    base = {
        "service": "futures_recorder",
        "now": datetime.fromtimestamp(now_ms / 1000, UTC).isoformat(),
        "duration_sec": 0.0,
        "disk_free_bytes": 300_000_000_000,
        "min_free_bytes": 50_000_000_000,
        "last_msg_ms": now_ms,
        "retention": {"days": 180.0, "max_total_bytes": 150_000_000_000},
    }
    base.update(overrides)
    return base, now_ms


def test_evaluate_healthy():
    data, now_ms = status()
    assert w.evaluate(data, now_ms=now_ms, warn_free_bytes=100_000_000_000,
                      max_status_age_s=60.0, max_msg_age_ms=120_000) == []


def test_evaluate_alerts():
    data, now_ms = status()
    assert any("desatualizado" in x for x in w.evaluate(data, now_ms=now_ms + 61_000,
                                                        warn_free_bytes=100_000_000_000,
                                                        max_status_age_s=60.0,
                                                        max_msg_age_ms=120_000))
    low, _ = status(disk_free_bytes=10_000_000_000)
    assert any("espaco livre baixo" in x for x in w.evaluate(low, now_ms=now_ms,
                                                             warn_free_bytes=100_000_000_000,
                                                             max_status_age_s=60.0,
                                                             max_msg_age_ms=120_000))
    no_ret, _ = status(retention={"days": 1.0, "max_total_bytes": 1})
    issues = w.evaluate(no_ret, now_ms=now_ms, warn_free_bytes=100_000_000_000,
                        max_status_age_s=60.0, max_msg_age_ms=120_000)
    assert any("retencao_dias" in x for x in issues)
    assert any("retencao_max_total" in x for x in issues)
    stale_msg, _ = status(last_msg_ms=now_ms - 121_000)
    assert any("sem mensagens" in x for x in w.evaluate(stale_msg, now_ms=now_ms,
                                                        warn_free_bytes=100_000_000_000,
                                                        max_status_age_s=60.0,
                                                        max_msg_age_ms=120_000))
    assert w.evaluate(None, now_ms=now_ms, warn_free_bytes=1, max_status_age_s=60.0,
                      max_msg_age_ms=1000) == ["status.json ausente ou ilegivel"]


def test_cli_healthy_and_alert(tmp_path, monkeypatch):
    status_path = tmp_path / "status.json"
    state_path = tmp_path / "state.json"
    data, _ = status()
    now_ms = int(datetime.now(UTC).timestamp() * 1000)
    data["now"] = datetime.fromtimestamp(now_ms / 1000, UTC).isoformat()
    data["last_msg_ms"] = now_ms
    status_path.write_text(json.dumps(data))
    assert w.main(["--status", str(status_path), "--state", str(state_path), "--no-notify"]) == 0
    state = json.loads(state_path.read_text())
    assert state["last_check"]["healthy"] is True

    data["disk_free_bytes"] = 1_000
    status_path.write_text(json.dumps(data))
    assert w.main(["--status", str(status_path), "--state", str(state_path), "--no-notify"]) == 0
    state = json.loads(state_path.read_text())
    assert state["last_check"]["healthy"] is False
    assert state.get("last_alert_ms")
    assert "ALERT" in (tmp_path / "futures-space-watch.log").read_text()
