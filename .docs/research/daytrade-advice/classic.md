# Classic strategies, textbook parameters, fixed on 2026-12-23 before any result
Spot, long or cash, 1 h candles of BTC, ETH, SOL, XRP (each from its listing). Three development periods:
A 2017-08 to 2021-12, B 2022 to 2023, C 2025-06 to 2026-10. 2024-01 to 2025-05 is sealed: not downloaded.
Decision on closed candles, trade at the next hour's open. Cost 11 bps per side (grid: 10, resting orders).
Daily rules decide once a day at 00:00 UTC. Coins weighted equally. One parameter set each, no tuning.
- trend50_200: hold while the 50-day average is above the 200-day average.
- trend_don: buy a close above the previous 20-day high, leave on a close below the previous 10-day low.
- trend_mom28: once a week, hold if the 28-day return is positive.
- swing: above the 100-day average, buy when daily RSI(14) falls below 40; leave at RSI above 55, below the average, or after 15 days.
- breakout: hourly close above the previous 24 h high with volume over twice the 24 h mean; leave below the previous 24 h low or after 72 h.
- boll: hourly close below the lower Bollinger band (20, 2); leave at the middle band or after 48 h.
- rsi: hourly RSI(14) below 30; leave above 50 or after 48 h.
- grid: 20 orders 1% apart, 10 each side, reset every 30 days, half invested at each reset.
- scalp: the boll rule on 5 min futures candles, 2022-2023, 6 bps per side, at most 1 h.
Read: yearly return, worst fall, and "timing" = return minus (average time invested x simply holding), per year,
with a 95% interval resampling whole weeks. Timing above zero means the rule adds something over holding less.
A rule is promising only if timing is above zero in A, B and C and its interval excludes zero in at least one.
