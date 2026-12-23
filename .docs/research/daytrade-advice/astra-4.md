# Astra · Round 4

## 1. What the data shows

**Nothing ready to build. Fix the learner before interpreting its results.** All numbers are exploratory measurements from the allowed archives. Rules and decisions are my recommendations. One basis point (bp) is 0.01%.

1. **An entire quarter disappears.** In `research/robots.py:walk_forward`, October's stop becomes January of the same year because `10 // 12` is zero. The original ridge produced 117 usable Fridays in 2021–23. Changing the year increment to `(month + 2) // 12` in memory restored 156. Both models share this code. Test that October and December receive predictions.
2. **Rich funding almost vanished.** Daily perpetual funding above 10 bp occurred on 2,849 / 12,056 / 148 / 2,981 contract-days in 2020–23. Of 138 premium-plus-funding entries, 131 occurred when over 40% of eligible contracts also paid above 10 bp. A common market event produced many apparently separate trades.
3. **The premium signaled recurring payments.** Per reserved position, funding contributed 47.8 bp, price convergence just 0.7, costs 8.5. One-day exits lost money. A seven-day hedge collected multiple settlements.
4. **Hedged still means margin risk.** One contract reached 3.98 times entry spot. Twice spot value as short collateral could have been liquidated despite matching units.

## 2. One candidate for confirmation only

**Collect persistent demand for leverage.** Speculators pay to keep leveraged longs. That demand can recur during rallies. The evidence covers only 11 active four-week blocks.

Use matching USDT symbols passing `robots.is_coin`. On UTC day D require perpetual turnover above $10m, spot above $1m, perpetual/spot close ratio strictly between 1.005 and 2. Require summed funding over the 24 hours ending at D's opening settlement above 10 bp. At D+2 open after settlement buy spot and short equal units of the perpetual. Exit seven days later after settlement. One position per coin, alphabetic priority, 15 slots, each 1/15 initial wallet, one sixth for spot and five sixths reserved against the short. Skip missing entries.

Charge spot/perpetual 16/8 bp each side, 11/6 on BTC, ETH, SOL and XRP. All 138 positions had 21 actual rates each. Settlement marks unavailable. I approximated them with midnight opens and intraday open/close midpoints. No liquidation engine or synchronized fill evidence.

**Net bp per slot** +39.9 [13.0, 60.9], 50,000 joint four-week calendar block resamples, 95%. The 0.125th percentile (5% divided by 40) was +7.5. Sparse blocks make this fragile. Removing best 1% (two) gives +37.8, deleting best rolling entry week +30.5. Doubling costs and pricing receipts at daily lows, payments at highs gives +26.8, trimmed +25.1.

| Entry year | Trades | Net bp | Excluding global best 1% | Stress |
|---|---:|---:|---:|---:|
| 2020 | 30 | 11.9 | 11.9 | 1.9 |
| 2021 | 107 | 48.2 | 45.6 | 34.1 |
| 2022 | 0 | — | — | — |
| 2023 | 1 | 1.2 | 1.2 | −7.5 |

Slots occupied averaged 4.4% of capital. Flat 87% of days. Simple wallet gain averaged **0.92% annually**, 94% of gains in 2021.

**Confirm once** on held-back June 2025–October 2026 daily pairs only, first two days warm-up, complete holds only. Same rules, actual settlements and margin checks. Reject on any unresolved exit, liquidation, fewer than 100 trades or eight active four-week blocks, nonpositive trimmed stress mean, or nonpositive stressed lower 5th percentile using the same bootstrap. Leave the sealed period closed.

## 3. Useful signals

**Keep market breadth for estimating funding only.** Adding the fraction above 10 bp to annual expanding ridge using own latest and seven-day average funding and basis reduced next seven-day funding absolute error by 0.4 bp [0.2, 0.6] from 37.3. Yearly improvements 2021–23 were 0.0/0.7/0.4, excluding best 1% of weeks 0.3. Too small to trade.

Corrected learner mean Friday rank correlation was .036. Adding all seven features changed it by −.016 [−.038,+.006], yearly −.013/+.002/−.038, trimmed −.021. Funding alone added .0006, trimmed −.0011. Keep neither. Intervals here use joint fortnight blocks, unadjusted.

## 4. Dead ends

Preliminary screens in net bp per gross exposure, equal dollars, BTC opposite directional positions. Each line gives pooled / excluding best 1% / 2020 through 2023. Dashes denote missing samples. Forced exits use last close with 1% penalty. Discard results dependent on them.

```text
Premium+funding    118 /112 / 34,142,—,3
Sticky funding      46 / 43 / 33,62,—,-6
New shorts          63 / 26 / -40,74,207,74
Drying turnover    -97 /-115/ -220,-403,-105,-39
Spot-led rise       -4 /-53 / -149,294,-107,-133
Derivatives fade    33 / 14 / -163,119,-23,103
Deep discount        9 /-77 / -232,575,-175,86
Funding recovery    -6 /-18 / -4,-140,-4,185
Flow buy             7 /-32 / -150,78,-39,-24
Flow sell           -3 /-15 / -65,-163,29,10
Spillover           19 / 15 / 3,31,—,-12
Isolated            34 / —  / —,34,—,—
Broad              123 /116 / 33,145,—,—
Majors              31 / 29 / 15,43,—,-5
Basis alone        -11 /-28 / 16,57,-331,-8
One day             -1 / -1 / -12,2,—,-24
Wide                24 / 21 / 21,41,-15,-9
```

## 5. All 40 looks

Scratch scripts under `explore-astra/`, in execution order.

- 1–10 `events.py` premium plus funding, sticky funding, new, dry, demand, casino, discount, fading, buy, sell.
- 11–18 `regime.py` coverage, spillover, isolated, broad, majors, basis alone, one-day exit, wider thresholds.
- 19–27 `signals.py` original ridge, taker divergence, turnover mix, ticket size, funding, basis, listing age, VWAP gap versus close gap, joint.
- 28–30 `correct.py` corrected baseline, funding, joint.
- 31–33 `verify.py` equal units, adverse marks plus doubled costs, longer blocks.
- 34–35 `forecast.py` own funding model, plus breadth.
- 36–40 `margin.py` six-unit reserve, stress, longer blocks, decomposition, wallet concentration.

No confirmation or sealed data accessed.
