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
