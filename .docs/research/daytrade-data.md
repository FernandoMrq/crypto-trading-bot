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
