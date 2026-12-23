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
