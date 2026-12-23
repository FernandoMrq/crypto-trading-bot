# cryptobot

Rust rewrite of a BSC/PancakeSwap new-pair research and trading bot. Plans live in
`.docs/plans/`; `.docs/STATUS.md` names the active one.

## Commands

- Test flow (run before every commit):
  `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
- With live code: add `cargo test --workspace --features live` once `crates/live` exists.

## Rules that are easy to break

- Raw token amounts are integers (`bot_core::Amount`); `f64` only in reports and model features.
- Every stored row has `available_at`; strategy code reads only through the point-in-time API.
- Strategy code receives data only through `bot_core::Context`; `crates/strategies` (future) must not depend on `store`.
- No secret (private key, keystore password, API token) in the repository, logs, errors, or chat.
- Signing and broadcasting code lives only in `crates/live`, compiled only with the `live` feature.

<!-- architecture-contract:start -->
## Project Architecture Contract

- Status: approved
- Decision: Ports and adapters as a Cargo workspace. `crates/core` holds pure domain types and rules (events, cursor, amounts, strategy and risk contracts, features). Adapters live in their own crates: `store` (local files), `collect` (HTTP and RPC ingestion), `sim` (replay and fill model), `strategies`, `model` (ONNX inference), `exec` (paper execution, alerts), `live` (keystore, signing, broadcasting). `crates/bot` is the composition root of the bot (binary `cryptobot`); `crates/app` (binary `cryptobot-app`) is a desktop window that reads the files the bot writes, sets the same stop flag as `cryptobot stop` and starts or stops the user units (the collectors, the paper run and one `cryptobot-robot@<id>` per candle robot).
- Rationale: One developer, one machine, a CLI daemon and a window that can be closed without stopping it. Crate boundaries make the no-lookahead and no-signer guarantees checkable with `cargo tree` instead of discipline, without services or a framework.
- Boundaries: `core` performs no IO and has no async or network dependency. `strategies` depends on `core` only and never on `store`, so strategy code cannot read the future. Only `live` may depend on signing crates, and `bot` depends on `live` only under the `live` cargo feature. `research/` (Python) only trains models from exported files and never runs inside the bot. `app` opens the store only for reading and never depends on `bot` (`cryptobot`), `live` or any signing crate.
- Dependency rule: `bot -> {collect, store, sim, strategies, model, exec, live?} -> core`; `app -> {exec, store} -> core`; `collect -> store -> core`; `sim -> store, core`; `exec -> sim, core`; `live -> exec, core`. No crate depends on `bot` or `app`; no cycles.
- SOLID: mandatory. Traits only at real variation points (event feed, executor, HTTP or RPC transport, clock); plain functions for pure transformations.
- Testing strategy: Unit tests beside the code, integration tests in each crate's `tests/`, fixtures captured from real data, property tests for invariants (point-in-time reads, risk limits), dependency-graph tests for the boundaries above. Network and chain calls go through traits with fakes; fork tests are opt-in (`--ignored`).
- Reassessment triggers: a second chain or DEX family, a second machine, a remote or web UI, or a need for a database server.
<!-- architecture-contract:end -->
