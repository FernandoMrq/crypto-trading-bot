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
| No-lookahead replay, cost model, risk engine, baselines, `replay` reports | implemented |
| Leakage-free features, labels and walk-forward folds (`dataset build`) | implemented |
| Calibrated gradient-boosted signal model (`research/`), `model_signal` replay; no edge established yet (see `.docs/research/model-card.md`) | implemented |
| Laya advisor | bounded veto module in `crates/model`; evaluation `insufficient data`, not promoted yet (see `.docs/research/laya-evaluation.md`) |
| Paper trading (simulated fills on live data), audit log, local alerts, kill switch | implemented (Telegram alerts [planned]) |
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

## Replay

`cryptobot replay` runs a baseline strategy over stored data without letting it see the future, charges the fill model's costs, and writes `runs/<id>/` (git-ignored) in the current directory.

```bash
cargo run --release -p cryptobot -- replay --strategy filtered_new_pair \
  --from 2026-11-24 --to 2026-11-28 --seed 1 --data-dir ~/.local/share/cryptobot
```

- **Strategies**: `no_trade`, `buy_every_new_pair`, `filtered_new_pair`, `model_signal` (needs `--model-dir`), `kline_momentum`; parameters in `config/strategies.toml`. `kline_momentum` is an engine check valued at bar closes with a fixed cost, not a tradable result.
- **Range**: `--from` inclusive, `--to` exclusive; RFC 3339, `YYYY-MM-DD` or Unix milliseconds. `--latency N` overrides `config/sim.toml`.
- **Files**: `run.json` (strategy, version, configuration and manifest hashes, git commit, seed), `trades.csv`, `equity.csv`, `metrics.json`. The same inputs give a byte-identical `metrics.json`.
- **Headline** is the net result in BNB after gas, fees and tax, with open positions marked at zero unless the token has a `Yes` sellability snapshot. Gross result is shown separately. Every output describes history through a cost model, not future results.
- `--sweep` reruns at latency 2, 4, 8, 20 blocks and slippage caps 500, 1500, 3000 bps (`sweep.csv`). `--walk-forward 30:7` replays consecutive test windows (`walk_forward.csv`); there is no random split.
- **Holdout**: `config/holdout.toml` defines a final period (a far-future placeholder until enough data exists). A range touching it is refused unless `--unlock-holdout`, and each unlock is appended to `runs/holdout-access.log`.
- A range with recorded gaps is flagged in `metrics.json` with the total gap time.

## Signal model

`research/` is a [uv](https://docs.astral.sh/uv/) project that trains the model from the files `cryptobot dataset build` writes; it never recomputes a feature and never runs inside the bot.

```bash
cryptobot dataset build --from 2026-11-23 --to 2026-11-30      # features, labels, folds
cd research && uv run ruff check && uv run pytest
uv run python train_gbt.py train --dataset <dataset dir> --out artifacts --seed 7
cryptobot replay --strategy model_signal --from <t> --to <t> --model-dir research/artifacts/<id>/fold_1
```

`train` writes, per fold, `model.onnx` and `model.json` (dataset id, feature manifest hash, calibration, thresholds, seed, library versions) plus `report.json`; `artifacts/` is git-ignored. The Rust side (`crates/model`) uses pure-Rust `tract-onnx`, refuses a model built for another feature manifest, and gives no opinion (never a buy) on missing, non-finite or out-of-range inputs. `replay --diagnostic-no-risk` replaces the risk engine for a labelled, non-tradable ranking check.

`paper` and `paper-compare` accept `--model-dir <folder with model.onnx and model.json>` for
`model_signal`; status and the audit `run_start` record carry the model identifier.

The bounded Laya advisor core (`crates/model/src/laya.rs`) renders point-in-time token text and
features like `research/laya_dataset.py`, caches answers by checkpoint revision and state hash,
turns timeouts/errors/out-of-range probabilities into `NoOpinion`, and is veto-only when attached
to `model_signal` (`ModelSignal::with_laya`). `replay`, `paper` and `paper-compare` accept
`--laya-url`, `--laya-revision`, `--laya-timeout-ms` and `--laya-min-win-probability` for a local
`laya-serve` HTTP backend (`POST /v1/systemone`). Laya was not promoted (`insufficient data`), so
no fine-tuned checkpoint or in-process `laya-rust`/ONNX backend is wired yet; see
`.docs/research/laya-evaluation.md` and `.docs/research/rust-port.md`.

## Paper trading

`cryptobot paper` runs a strategy on the store the collector fills, with the replay engine's
risk checks and fill model and no ability to sign (the default build has no signing crate; a
test checks the dependency tree). It only reads the store, so it runs beside the collector.
Operation, alerts and the kill switch: [`.docs/ops/runbook.md`](.docs/ops/runbook.md).

```bash
cargo run --release -p cryptobot -- paper --strategy filtered_new_pair   # until Ctrl-C
cargo run --release -p cryptobot -- paper --strategy model_signal \
  --model-dir <folder with model.onnx and model.json>
cargo run --release -p cryptobot -- status
cargo run --release -p cryptobot -- stop      # kill switch: buys rejected, sells allowed
cargo run --release -p cryptobot -- resume
cargo run --release -p cryptobot -- paper-compare --run-dir <data-dir>/paper/<run-id>
```

## Desktop app

`cryptobot-app` is a native window (interface in Portuguese) over the same data folder. Its
health screen shows the two services, the age of the newest event, candle and token snapshot,
free disk, the current paper run and model, and the last alerts. Its live screen replays the
current run's `audit.jsonl`: day and accumulated results, buy decisions and why one was refused,
closed trades with a price chart read from the store, and open positions. Its controls pause and
resume buys (the `cryptobot stop` switch and its alert), start, stop and restart the `cryptobot-paper` service
and restart the collector, and show why real money is locked; it cannot sign or enable live.
Closing it stops nothing.

```bash
cargo run --release -p app                # honors CRYPTOBOT_DATA_DIR
```

## History

Before 2026-11 this repository held a .NET 6 WinForms bot. It was removed; git history keeps it.
Its tracked SQLite database had a wallet table with a private-key column, so any wallet used
with that version must be treated as exposed.
