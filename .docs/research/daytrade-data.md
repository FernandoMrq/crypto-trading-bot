# Public Binance USD-M futures market data recorder (2026-12-24)

Written before the first recording. Part of the intraday line that stays in this repository:
the old 2022-2023 `rank_objective` line retired after the hold test failed
(`daytrade-hold-results.md`), and this starts the new forward data collection with no new model
on old years. The sealed period 2024-01-01 to 2025-05-31 remains closed and is not downloaded.

## Scope of the first 24 h measurement

- Venue: Binance USD-M futures public market WebSocket streams on
  `wss://fstream.binance.com/public` (depth) and `wss://fstream.binance.com/market`
  (trades, mark price, liquidations). No API key, no account and no order.
- Symbols (8 liquid coin perpetuals, chosen 2026-12-24 by 24 h quote volume among
  `PERPETUAL` + `COIN` + `USDT` contracts listed before 2024): `BTCUSDT`, `ETHUSDT`,
  `ZECUSDT`, `SOLUSDT`, `XRPUSDT`, `DOGEUSDT`, `NEARUSDT`, `BNBUSDT`.
- Streams per symbol: top 10 book levels as partial depth snapshots every 100 ms
  (`<symbol>@depth10@100ms`), aggregated trades (`<symbol>@aggTrade`), mark price and
  funding rate every 1 s (`<symbol>@markPrice@1s`). Liquidations: all-market
  `!forceOrder@arr`, filtered to the eight symbols.
- Storage: `/mnt/dados/cryptobot/futures/` only, never `/mnt/dados/resgate-windows`.
  Each line is `<local receive ms> <compact JSON payload>\n`, compressed with zstd into
  hourly files under `YYYY-MM-DD/<SYMBOL>/<stream>-<HH>.jsonl.zst`. A disk guard stops the
  recorder if free space on the output disk falls below 50 GB.
- Duration: one 24 h measurement run (`--duration-sec 86400`), then stop and inspect size,
  message rate, gaps and reconnects. No long retention, REST open-interest/long-short
  polling, 100 ms vs coarser depth, or bulk historical download until that measurement is
  reviewed. Existing disks only; no storage purchase.

## What the data is for, and what it is not

The first goal is to verify that a usable forward order-flow/book sample can be recorded
inside the available storage and to measure bytes/day before fixing retention. Any model,
feature or strategy test on this new data needs its own pre-registered protocol; this
recorder does not open the sealed 2024-2025 period, does not touch the failed 2022-2023
line and does not authorize real money.

## Forward futures pipeline and venue check (2026-12-24)

While the 24 h measurement runs, parallel workers added three reviewed pieces in this project:

- `research/futures_reader.py` + 12 tests: read-only streaming reader and integrity summary for
  the recorder's `.jsonl.zst` files (concatenated frames, live unterminated tails, bad lines,
  hour coverage, latency, clearly labelled bytes/day projection). Partial ~7.1 h read:
  238,741,213 compressed bytes / 1.78 GB uncompressed / 5.6 M records, linear projection
  ~805 MB/day compressed (~6.0 GB/day uncompressed), latency mean 142.3 ms (p95 146 ms),
  0 bad lines/frames, 32 open live tail frames, only expected empty liquidation hours.
- `research/futures_features.py` + 10 tests: causal UTC-ms feature grid (no lookahead, explicit
  staleness ages) with 28 features for book (mid/spread/microprice/top-5/top-10 and
  depth-weighted imbalance), aggTrade flow (notional, imbalance, VWAP), mark/funding basis and
  priced liquidations. Live schema verified: `depth10@100ms` sends full top-10 replacement
  snapshots despite `e=depthUpdate`; `m=False` is a taker buy; mark `r` is funding and `T` is
  next funding time.
- `.docs/research/venue-eligibility.md`: Binance Brazil does not offer derivatives to Brazil
  residents (self-initiated ADGM international account is uncertain/outside CVM/BCB); Bybit and
  OKX derivatives are restricted for Brazil; Hyperliquid does not list Brazil as restricted but
  is unlicensed/non-custodial; B3 BIT futures are a regulated domestic fallback. Written venue
  confirmation and Brazilian legal/tax counsel are prerequisites before any real money.
- App `job-runner` slice (`crates/app/src/jobs.rs`, `372b130`): typed replay jobs run as
  transient systemd user services with progress/log, cgroup cancel and a 40 GB disk guard; app
  tests 120 passed, 1 ignored, clippy clean.

No new model, no feature/strategy result, no sealed period access, and no real-money change.

## 24 h measurement result (2026-12-25)

The one-shot run finished cleanly: `cryptobot-futures-record.service` is inactive with
`Result=success`, exit status 0, at 2026-12-25T14:15:10Z (duration 86,400 s timed out=True).
The service was not restarted and `/mnt/dados/cryptobot/futures` was read only. The recorder
wrote 785 `.jsonl.zst` hourly files plus `status.json` (648 MiB on disk, 642.9 MiB compressed
payload): 15,116,286 records, 4.9 GiB uncompressed, first receive 2026-12-24T14:15:06.447Z,
last 2026-12-25T14:15:05.466Z (24.00 h). Integrity: 0 bad lines, 0 incomplete trailing lines,
0 corrupt frames, 0 unterminated tail frames, `bad_json=0`. Receive latency: mean 142.6 ms,
p50 139, p95 150, p99 208, min 126, max 1,631 ms.

| Stream | Records | Compressed | Uncompressed | Latency mean/p95 ms |
|---|---:|---:|---:|---:|
| depth | 6,206,569 | 421.7 MiB | 3.4 GiB | 139.1/144 |
| agg_trades | 8,212,768 | 194.2 MiB | 1.4 GiB | 140.0/145 |
| mark_price | 691,176 | 26.7 MiB | 123.4 MiB | 204.2/215 |
| liquidations | 5,773 | 341.9 KiB | 1.2 MiB | 139.1/144 |

Layout is `YYYY-MM-DD/<SYMBOL>/<stream>-<HH>.jsonl.zst` for 8 symbols × 25 hourly slots.
Depth, agg_trades and mark_price each have 25/25 hours per symbol; liquidations have 185 files
(17-25 per symbol), the only empty hours, as expected for sparse liquidations. The recorder
ignored 21,176 out-of-universe liquidation messages. Connection log: one public_depth reconnect
on 2026-12-24 19:23:00-02Z (~1.9 s) and one market reconnect on 19:29:00-02Z (~2.0 s), each
with one `ConnectionClosedError`; no dense hour file is missing and no corruption was found.
The final status shows both sockets disconnected because the run stopped.

Linear projection from the 24.00 h window: 674,161,611 compressed bytes/day (642.9 MiB/day;
5,266,014,266 bytes/day uncompressed). `/mnt/dados` has 302 GiB free (323.9 GB); after the 50 GB
minimum-free guard, ~273.9 GB headroom is ~406 days at that rate (480 days to empty; 365 days
would use ~246 GB compressed). Recommendation: keep the complete 24 h sample intact; before
any continuous recording, set rolling retention and a size cap, e.g. 180 days (~121 GB
compressed) with a 150 GB cap plus the existing 50 GB guard. No retention setting, service unit
or recorder code was changed by this review.

Reader/feature notes remain: `research/futures_reader.py`/`futures_features.py` are read-only
tools with 10 feature tests; depth payloads are full top-10 replacement snapshots despite the
`depthUpdate` name, and `aggTrade.m=False` is a taker buy. The earlier ~7.1 h partial projection
(~805 MB/day) is superseded by this full-day result. No model, feature/strategy verdict, sealed
data, order or real-money change was made.

## Continuous recording and space monitoring (2026-12-25)

After the 24 h review, the owner authorized starting continuous recording now and watching disk
space. `config/futures-recorder.toml` now sets `retention_days = 180.0` and
`max_total_gb = 150.0` (keeping the existing `min_free_gb = 50.0` hard guard), and
`deploy/cryptobot-futures-record.service` runs without `--duration-sec` with
`Restart=on-failure`. The updated unit was installed and started at 2026-12-25T15:33:40Z;
`cryptobot-futures-record.service` is enabled and active/running.

`research/futures_recorder.py` prunes at startup and every 300 s in maintenance: hourly
`.jsonl.zst` files whose hour end is older than the 180-day cutoff are removed, then the oldest
remaining hourly files are removed oldest-first until the total compressed data size is at most
150 GB. Open hourly files and non-data files (`status.json`, etc.) are never deleted; no writes
occur outside the output directory. `status.json` now includes `retention` (`days`,
`max_total_bytes`, `pruned_files`, `pruned_bytes`, `last_prune_at`). The 50 GB free-space guard
still stops the recorder cleanly; with `Restart=on-failure` a clean guard stop is not
auto-restarted, while an unexpected crash restarts after 10 s.

A new alert-only watcher `research/futures_space_watch.py` runs as the user oneshot unit
`cryptobot-futures-watch.service` from the enabled `cryptobot-futures-watch.timer` every
5 minutes. It reads `status.json` (read-only; no data-directory writes) and checks status
freshness (<= 60 s), continuous mode (`duration_sec == 0`), free space (warn below 100 GB),
retention (180 days / 150 GB), and message freshness (<= 120 s). On failure it prints and
writes an alert to the journal/log (`~/.local/state/cryptobot/futures-space-watch.log`),
attempts a desktop `notify-send`, and records state in
`~/.local/state/cryptobot/futures-space-watch.json`; alerts repeat at most every 30 minutes
and the job always exits 0 (alert-only). The first run at 2026-12-25T15:36:38Z reported
healthy: `/mnt/dados` had 323.9 GB free, both sockets connected, `bad_json=0`, retention
enabled with 0 files pruned (the existing 24 h sample is retained).

Tests: futures recorder/reader/features and watcher tests pass (33 targeted); full `research`
suite 312 passed and Ruff clean. No model, sealed data, other collector/service, or real-money
change was made.
