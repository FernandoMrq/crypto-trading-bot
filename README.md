# cryptobot

Research and trading bot for newly launched BSC tokens on PancakeSwap V2, written in Rust.

The goal is evidence first: collect data locally, replay it as if it were live without
seeing the future, and only then trade with small, capped amounts. Nothing here promises
a return; a replay that shows no edge is a valid outcome.

## Status

| Capability | State |
|---|---|
| Rust workspace, domain types (`Cursor`, integer `Amount`) | implemented |
| Local immutable data store | implemented |
| Binance kline, BSC pair and token snapshot collectors, `collect run` daemon, `data report` | implemented |
| No-lookahead replay, cost model, risk engine | [planned] |
| Numeric signal model, Laya advisor evaluation | [planned] |
| Paper trading, alerts, kill switch | [planned] |
| Encrypted bot wallet and live trading behind a gate | [planned] |

Plans: [`.docs/plans/`](.docs/plans/). Current focus: [`.docs/STATUS.md`](.docs/STATUS.md).

## Collect data

```bash
# BSC head + token snapshots + Binance tail in one process (SIGTERM or Ctrl-C stops it cleanly)
cargo run --release -p cryptobot -- collect run \
  --rpc-config config/rpc.toml --binance-config config/binance-symbols.toml \
  [--data-dir P] [--backfill-blocks N] [--binance-from 2026-10]

# Coverage per table: rows per UTC day, first/last cursor, gaps, sellability, disk usage
cargo run --release -p cryptobot -- data report [--data-dir P] [--days 7]

# Re-derive all tables from the raw segments (collector must be stopped)
cargo run --release -p cryptobot -- data rebuild [--data-dir P]
```

`collect binance` and `collect bsc` run one collector each. A range that no endpoint serves is
retried with backoff and recorded as a gap only after `gap_after_secs` (default 6 h).

**Data directory:** `--data-dir`, else `$CRYPTOBOT_DATA_DIR`, else `~/.local/share/cryptobot`.
It holds `manifest.jsonl`, `raw/` (checksummed segments), `tables/` (Parquet by UTC date of
`available_at`) and `.lock`.

**Lock:** every writing command takes an exclusive lock on `<data-dir>/.lock` and refuses to
start when another process holds it. The kernel releases it when the process dies, so a stale
file never blocks. `data report` takes no lock and only reads.

**Unattended:** [`deploy/cryptobot-collect.service`](deploy/cryptobot-collect.service) is a
systemd user unit (restart on failure, SIGTERM stop); its header lists the install steps,
including `loginctl enable-linger`.

## Build

Requires the Rust toolchain pinned in `rust-toolchain.toml`.

```bash
cargo build
cargo run -p cryptobot -- --version
```

## Test

```bash
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```

## History

Before 2026-11 this repository held a .NET 6 WinForms bot. It was removed; git history keeps it.
Its tracked SQLite database had a wallet table with a private-key column, so any wallet used
with that version must be treated as exposed.
