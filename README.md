# cryptobot

Research and trading bot for newly launched BSC tokens on PancakeSwap V2, written in Rust.

The goal is evidence first: collect data locally, replay it as if it were live without
seeing the future, and only then trade with small, capped amounts. Nothing here promises
a return; a replay that shows no edge is a valid outcome.

## Status

| Capability | State |
|---|---|
| Rust workspace, domain types (`Cursor`, integer `Amount`) | implemented |
| Local immutable data store | [planned] |
| Binance kline and BSC pair collectors | [planned] |
| No-lookahead replay, cost model, risk engine | [planned] |
| Numeric signal model, Laya advisor evaluation | [planned] |
| Paper trading, alerts, kill switch | [planned] |
| Encrypted bot wallet and live trading behind a gate | [planned] |

Plans: [`.docs/plans/`](.docs/plans/). Current focus: [`.docs/STATUS.md`](.docs/STATUS.md).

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
