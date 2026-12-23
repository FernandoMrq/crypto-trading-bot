# Robots from every strategy discussed: rules fixed on 2026-12-23, before any result

Goal: one slow-trend robot, one robot that learns from all the strategies together, and the day-trade
tests agreed in the debate. Nothing here is proven until it passes the marks below.

## Data

- Binance spot daily candles of every USDT pair in the public archive, dead coins included. Stablecoins,
  fiat, wrapped and leveraged tokens (UP, DOWN, BULL, BEAR) removed. LUNA is split at 2022-05-28, when the name was reused.
- Months used: 2017-08 to 2023-12 and 2025-06 to 2026-10. **2024-01 to 2025-05 stays sealed: not downloaded.**
- Universe: each month, the 30 pairs with the highest median daily quote volume of the previous month, with
  at least 90 days of candles. A coin that stops trading is sold at its last close minus 1%.
- Periods: A 2018-2021, B 2022-2023, C 2025-09 to 2026-10 (after 90 days of warm-up).

## Robot 1, slow trend (one look)

- Every day, for each coin: average of three votes, "the return of the last 14, 28 and 56 days is positive".
  Weight = votes / 3 x 1/30 of the wallet. Spot, long or cash. Trade at the next open, 16 bps per side.
- Test universe excludes BTC, ETH, SOL and XRP, where the idea was found.
- Pass: timing (return beyond holding the same average amount) with a lower 95% bound above zero over
  A, B and C together, four-week blocks, and positive in B and C joined.

## Robot 2, all strategies together (trained)

- Inputs, all known at the close: returns of 1, 3, 7, 14, 28, 56 days; close against the 50 and 200-day averages;
  distance to the 20-day high and 10-day low; RSI(14); Bollinger position (20, 2); volume against its 20-day mean;
  volatility of 7 and 30 days; the same returns ranked within the day; BTC returns of 7 and 28 days and the share of coins rising.
- Target: next 7-day return, divided by the coin's 30-day volatility.
- Models: ridge, and LightGBM (15 leaves, 200 trees, rate 0.03, at least 500 rows per leaf). Two looks.
- Trained again every quarter with past data only, last 8 days dropped. First prediction 2019-01.
- Trading: every day one seventh of the wallet buys the 6 highest predictions among those above zero, held 7
  days, sized by 1/volatility. 16 bps per side. Spot, long or cash.
- Tuning is allowed on A and B only, every try is counted and listed. The chosen version sees C once.
- Pass: beats robot 1 and holding the same average amount in C, and the A+B lower bound is above zero
  after correcting for the number of tries.

## Day-trade tests (futures, 2022 to 2023)

As voted in rounds 2 and 3, on 30 futures chosen monthly by the previous month's volume, original four excluded:
ranking coins (8 h and 24 h), crowded side (8 h and 24 h), and one trained model on hourly inputs with every
signal plus funding and open interest. Written in detail before that data is opened.

## Details fixed before the first run

- Size in robot 2: one sixth of the day's slice times min(1, 4% / the coin's 30-day daily volatility); the rest is cash.
- Both robots trade back to their target weights every day and pay 16 bps on everything traded.
- A gap of missing days with the price changing over three times is a new coin (renamed or re-denominated).
- Benchmark: the equal-weight universe, held with the robot's average invested share of that period, without costs.

## Robot 2, versions 3 and 4, fixed before the run (2026-12-23)

Reason: versions 1 and 2 stay 60% to 78% invested and fall 55% to 74%. Same predictions as ridge version 2,
only the trading changes. Tries 5 and 6, periods A and B only.

- Version 3: no purchase for 7 days after a coin moves over 20% against the market in a day; then all weights shrink
  together when the basket's volatility over the last 30 days is above 2% a day.
- Version 4: version 3 times the share of BTC's three trend votes (14, 28, 56 days) that are positive.
- Wanted: worst fall under 40% in both periods, without a lower timing than version 2 in both of them.

## Day-trade tests, details fixed before opening the data

**Ranking** (Opus, round 2): rules in the header of `research/ranking.py`. Two looks.

**Crowded side on 30 coins** (two looks, `research/crowded.py`): futures, 2022-2023, the 30 most traded
of the previous month without BTC, ETH, SOL and XRP, dead contracts included.

- Signal as in `daytrade-advice/fut-protocol.md` (F1): 24 h growth of open interest above its 80th percentile
  and last funding above its 90th: short; below its 10th: long. Percentiles of the previous 60 days, refreshed daily.
  Open interest is used one 5-minute bar late, entry one full bar after the signal, one position per coin.
- Look 1, day trade: entry before 16:00 UTC, hold 8 h. Look 2: any hour, hold 24 h.
- Cost per side 8 bps (volume ranks 1 to 15) or 11 bps (16 to 30), real funding. Stress: 15 bps per side.
- Missing price at the exit: last price minus 1%. No entry on a missing candle.
- Pass: at least 400 trades; lower bound of the 97.5% interval above zero, whole weeks of all coins together;
  both years positive; positive without the best and the worst 1% of trades; positive under stress.
- The same trades with an opposite BTC position are shown for information only.

## The one confirmation, fixed on 2026-12-23 before opening the kept futures

After round 5 (`daytrade-advice/*-5.md`). Dropped by everyone: DeepSeek's new-coin rule, the spot/perpetual hedge, version 4.
Program: `research/confirm.py`; it must first reproduce the published 2019-2023 numbers. One run with `--kept`.

1. **BTC trend** (Opus, round 5): BTC share = votes / 3 (returns of 14, 28, 56 days above zero) x min(1, 2% / BTC's 30-day
   daily volatility). Rest in USDT. Next open, 11 bps per side. Against the same average share of BTC.
   The 30-coin list with the same brakes (16 bps) runs beside it: it replaces BTC alone only if its yearly timing is higher.
2. **Weekend trend** (Opus, round 4, withdrawn by its author, wanted by the other two): robot 1's coins and votes, held only from
   Friday 00:00 to Sunday 00:00 UTC, 16 bps per side. Against the same average share of the list; it must also earn more per
   invested day than the same votes on the other five days.
3. **Funding carry** (Opus, round 4): every USDT perpetual over 5 million USDT a day (7-day mean), 60 days old. Buy the fifth with the
   lowest 7-day funding, short the highest, sides balanced by 60-day market sensitivity, total twice the wallet, seven daily
   slices of 7 days. 8 bps per side on all trading, price drift included, real funding. Against zero.

Periods: 1 and 2 on 2025-09 to 2026-10, 3 from 2025-08. Four results are shown, so intervals are of 97.5% (1.25% per side).

- **Proven**: lower bound above zero.
- **Goes to paper money as "in test"**: result against its comparison above zero, still above zero without the best 1% of days, and
  worst fall under 30% (BTC trend) or 40% (others). For carry also: funding received above trading costs.
- **Dropped**: anything else. No second version is tried on these months.

Known limits: one year can reject, hardly prove. These months are not clean for 1 and 2: a 28-day BTC rule (+11 timing) and the
whole-week trend on the list (-6) were already seen there. The only clean test of BTC trend is forward, on paper.
