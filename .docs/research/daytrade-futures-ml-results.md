# Day-trade learner on 30 futures, 8 h: result (2026-12-23)

Protocol written before training: `daytrade-futures-ml.md`. Program: `research/daytrade_futures.py`;
tests: `research/tests/test_daytrade_futures.py`. One run, no version 2 on these years.

## Result: fails, day-trade robot stays off

Development period 2022-07-01 to 2023-12-31 15:00 UTC (18 months, 6 predicted quarters, 1,646
8-hour slots, 9,876 trades, 79 weeks). Costs: 8/11 bps per side by monthly volume rank plus real
funding; stress 15 bps per side.

| Metric | Result | Mark | Pass |
|---|---:|---:|---:|
| Trades | 9,876 | >= 2,000 | yes |
| Gross per trade | +5.98 bps | - | - |
| Funding per trade | -0.91 bps | - | - |
| Cost per side (mean) | 9.41 bps | - | - |
| **Net per trade** | **-13.75 bps** | > 0 | no |
| 97.5% weekly-block interval | [-19.10, -8.50] | lower > 0 | no |
| 2022-H2 / 2023 net | -10.88 / -15.20 bps | both > 0 | no |
| Trimmed net (without best and worst 1%) | -11.02 bps | > 0 | no |
| Stress 15 bps per side, lower bound | -30.29 bps | > 0 | no |
| Worst fall, compounded slots | -91.0% | > -40% | no |
| Random 3+3 control mean (97.5th pct) | -19.13 (-15.21) bps | beat it | yes* |
| Rank correlation, prediction vs relative return | +0.027 (+0.040 2022-H2, +0.018 2023) | report | - |

\* The model beats random selection by about 5.4 bps per trade, but both lose after costs.

Quarterly net per trade: 2022-Q3 -16.6, 2022-Q4 -5.2, 2023-Q1 -21.4, 2023-Q2 -13.5,
2023-Q3 -15.7, 2023-Q4 -10.3 bps. Quarterly rank correlations: +0.043, +0.034, +0.007,
+0.018, +0.038, +0.024.

Legs: long gross +9.3 / net -9.3 bps; short gross +2.7 / net -18.2 bps. Forced exits: 12.
Prediction deciles, mean realized relative return (bps, low to high):
-9.8, +0.8, -2.0, -0.1, +0.4, +2.0, -0.3, +2.9, +3.0, +3.1. The top-bottom decile spread is
about +12.9 bps gross, below the roughly 19 bps round-trip cost.

## Reading

- The model does learn a small cross-sectional ranking signal (rank correlation positive in all
  six quarters, top decile above bottom), but it is about 6 bps per trade gross and costs are
  about 19 bps. It is not close to paying for trading.
- Long and short legs both lose after cost; the result is not one bad coin, one week or one
  quarter: every quarter is negative.
- The sealed period 2024-01 to 2025-05 remains closed. The protocol allows opening it only after
  a development pass. No second version, threshold or horizon is tried on 2022-2023; doing so now
  would be fitting to the result just seen.

## What the data used

- Monthly 30-coin universe from `robots.universe` excluding BTC, ETH, SOL, XRP and index products:
  101 different contracts over 24 months, 30 per day, 525,360 universe coin-hours.
- 60 features (36 own, 9 market, 12 cross-sectional rank, 3 time); open interest and long/short
  metrics delayed one 5-minute bar; funding only from settlements before the decision bar.
- LightGBM L2, 15 leaves, 100 trees, rate 0.02, seed 7; retrained at each quarter start on past
  rows only, dropping rows whose 8-hour label ends after the quarter start. Predictions cover
  17,512 hourly decision rows; trading only at 00:00, 08:00 and 16:00 UTC.
- Missing open is 0.33% of allowed coin-hours; target missing 0.49%; `ls_top` metrics missing for
  40.7% (LightGBM handles missing features; no rows were filled with invented values). No sealed
  or post-2023 data was read.

## Reproduce

```bash
cd research
uv run python daytrade_futures.py build   # caches the 101 symbol feature files in .tmp/fut_intraday
uv run python daytrade_futures.py run     # one look, about 15 s after the cache
uv run pytest tests/test_daytrade_futures.py -q
```
