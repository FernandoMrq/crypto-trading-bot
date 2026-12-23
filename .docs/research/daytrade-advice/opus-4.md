# Exploration: Opus 5.6, fourth answer

**Nothing here is ready to build.** Two candidates deserve the single confirmation. What survives correction for many looks is **which coins to avoid**.

Data to 2023 only; I opened no kept data. 100 bps = 1%. "Against the market" = minus the equal-weight average of coins trading over 1 million USDT a day. Brackets: 95% intervals from whole weeks or four-week blocks. Entry: next daily open.

## 1. What the data shows

1. **Coins that crash alone keep crashing.** After a day more than 20% below the market, the next 7 days lose another **11.4%** against it [-14.8, -7.7]: 291 cases, negative every year from 2021 to 2023.
2. **New spot listings sink.** Bought 3 to 7 days after listing: **-3.9%** in a week [-6.0, -1.8], 2,038 entries, negative in five of six years.
3. **Big jumps fade.** After a day 20% to 50% above the market: **-3.1%** in 7 days [-4.8, -1.4].
4. **A new futures contract often marks the top.** Hot coins get one, then lose **13%** against the market in 30 days [-21, -6]: 147 cases; +3% in 2022.
5. **The typical coin loses; a few winners carry the average.** Calm coins rank better than wild ones every year (rank correlation 0.10), yet the profit gap is not significant (0.5% a week [-0.5, +1.5]). **Good ranking is not money.**

Patterns 1 to 3 survive correction for 100 looks. Pattern 4 survives 40, not 100.

## 2. Candidates

Neither survives correction for 40 looks (corrected p about 0.49 and 0.19).

### A. Get paid for the unpopular side (futures, not day trade)

- **Rule:** perpetuals trading over 5 million USDT a day (7-day mean), 60+ days old. Each day, rank by mean daily funding of the last 7 days. Buy the lowest fifth, short the highest fifth, equal size within each side, sides balanced by 60-day market sensitivity. Hold 7 days, one seventh renewed daily.
- **Who pays:** traders who pay funding to stay in crowded bets.
- **Result after 8 bps per side and real funding**, with total positions of twice the wallet: **+53% a year** [+12, +95]. 2020 +118, 2021 +113, **2022 -7, 2023 +24**. 2022-23 alone: +9 [-24, +42].
- **Parts:** funding alone pays +32 a year and is steady (+28 and +24 in 2022 and 2023). Price moves add an unreliable +29 [-9, +70].
- **Without the best 1% of days:** +31. At 16 bps per side: +44.
- **Size:** 1,243 days, about 77 coins, 29% of the wallet traded daily. Worst fall -27%.
- **What kills it:** funding shrinking below costs (about 8% a year), or a squeeze in shorted coins.
- **Confirmation:** same rule on 2025-06 to 2026-10, first trade after 60 days. Pass: net above zero, funding part above costs, still positive without the best 1% of days. The standard error is about 27% a year: this can reject it, not prove it.

### B. Weekend trend (spot, two days a week)

- **Rule:** robot 1's coins and votes (14, 28, 56 days), invested only from Friday 00:00 to Sunday 00:00 UTC.
- **Who pays:** unknown. **This is its weakest point.**
- **Result after 16 bps per side:** +27% a year [+10, +44], worst fall -26%. Beyond holding the same average amount: **+18** [+6, +31]; by year from 2018: +5, +22, +17, +47, -2, +18.
- **Without the best 1% of weekends:** 45 bps per weekend against 53.
- **Size:** 297 weekends, about 5,800 coin positions, 41% of the wallet on those days.
- **Support:** Friday plus Saturday gave BTC, ETH, SOL and XRP 100 of their 183 bps per week before costs, 2017-2023. Negative in 2022.
- **Warning:** my last look, built from earlier ones. Without the votes: +14 [-11, +38].
- **Confirmation:** robot 1's period C, one run. Pass: timing above zero and, per day invested, better than the same votes on the other five days.

## 3. Useful signals

I measured each signal **alone** (rank correlation, next 7 days). I did **not** measure what it adds to robot 2: no looks left. The first two may partly repeat its volatility input.

| Signal | Rank correlation | Years with same sign |
|---|---|---|
| Largest daily rise in 28 days | -0.086 [-0.106, -0.066] | 5 of 5 |
| Days since listing | +0.079 [+0.057, +0.102] | 5 of 5 |
| Volume, 7 against 90 days | -0.058 [-0.075, -0.039] | 4 of 5 |
| Close position in the day's range, 7 days | +0.031 [+0.014, +0.048] | 5 of 5 |

- **Futures price against spot, 3 days:** buying the cheapest and shorting the dearest earned +47% a year [+16, +81], positive in all four years. Same mechanism as A; closing-price noise may inflate it.
- **Suggested vetoes, untested:** 7 days after a move over 20% against the market; 30 days after a coin's futures contract opens.
- **Test:** robot 2 with and without these, judged by profit after costs.

## 4. Dead ends

- **Shorting crashed coins** in futures: +5.0% in 7 days [-3.7, +13.6], too few cases.
- **Shorting new contracts,** 14 or 30 days: not significant.
- **Shorting jumps:** works above 50%, vanishes at 40%, loses at 30%. One trade lost 452%.
- **Calm against wild coins** in futures: +18% a year [-36, +74].
- **Coins that follow late; volume shock without a price move:** nothing.
- **Buying after market crashes:** +2.1% next day after falls over 10%, only 55 days.
- **Dispersion, market sensitivity, price level, illiquidity, trade size, taker share:** weak or unstable.
- **Trend on the calmer half only:** +5 [-8, +19].

## 5. Looks

**39 numbered looks; about 100 result rows** counting variants (no 21). Strictly, I passed the limit of 40: correct for 100.

- **1-5:** listing age, big moves, volume shocks, market crash days, weekday.
- **6-8:** futures shorts.
- **9-20:** largest rise, volatility (total, own), market sensitivity, late followers, illiquidity, volume trend, taker share, trade size, price, age, close position.
- **22-26:** jump thresholds, calm against wild, funding rank, futures against spot, contract openings.
- **27-29:** hour of week, Friday-Saturday, dispersion.
- **30-35:** A: exact funding, double cost, 1-day signal, 28-day hold, thirds, large contracts.
- **36-40:** contracts on old coins, calm trend, calm held, weekend held, weekend trend.

One filter wrongly dropped futures days; numbers above are after the fix.
