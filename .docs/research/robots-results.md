# Robots trained so far

Rules: `robots-protocol.md`. Program: `research/robots.py`. "Timing" is the yearly return beyond holding the
same average share of the same coins; intervals of 95%, four-week blocks.

## Version 1 (2026-12-23)

Data: 21,017 monthly files of 733 pairs, checksums verified, no day of the sealed period. The monthly list
has the 30 most traded coins of the previous month, dead coins included.

**Slow trend on 30 coins, without the four where it was found: fails.** The mark was a lower bound above zero.

| Period | Per year | Same share held | Timing |
|---|---|---|---|
| 2018-2021 | +48% | +16% | +29 [-1, +62] |
| 2022-2023 | -16% | -21% | +7 [-24, +41] |
| 2025-09 to 2026-10 | -27% | -22% | -6 [-31, +20] |
| All together | | | +17 [-4, +39] |

**All strategies together: weak and not proven.** The first run skipped every fourth quarter (the quarter
ended in January of the same year; found by Astra, reproduced by a failing test, fixed). Results after the fix.
Version 2 adds the signals Opus found in round 4: biggest rise in 28 days, days since listing, volume trend, close
position in the day's range, best and worst day against the market. Tries counted: 4. Recent period not opened.

| Model | 2019-2021 timing | 2022-2023 timing | Together | Rank correlation |
|---|---|---|---|---|
| Ridge | +11 [-20, +44] | +8 [-16, +34] | +10 [-14, +37] | +0.018, +0.019 |
| Trees | +1 [-35, +35] | +19 [-10, +49] | +8 [-20, +36] | +0.017, +0.047 |
| Ridge, version 2 | +10 [-21, +43] | +20 [-5, +47] | +14 [-10, +40] | +0.036, +0.021 |
| Trees, version 2 | +2 [-33, +36] | +15 [-13, +42] | +7 [-20, +35] | +0.029, +0.026 |

All eight period results are positive, none is distinguishable from luck, and the worst falls are 55% to 74%:
the robot stays 60% to 78% invested and falls with the market.

**Versions 3 and 4: risk brakes on ridge version 2 (tries 5 and 6).** Rules fixed before the run in the protocol.

| Version | 2019-2021 | Fall | 2022-2023 | Fall | Timing together, 97.5% interval |
|---|---|---|---|---|---|
| 3: vetoes and volatility cap | +75% a year | -43% | -9% a year | -51% | +13 [-8, +35] |
| 4: version 3 times BTC's trend votes | +76% a year | -34% | +12% a year | -28% | +24 [+2, +48] |
| Control: whole list, no model, brakes of version 4 | +63% a year | -35% | +14% a year | -30% | |

Version 4 meets the mark written for it (falls under 40%, timing not lower). It is still **not proven**:

- Corrected for six tries its timing is +24 [-2, +53].
- **The model adds nothing measurable.** Version 4 minus the control: +4% a year [-7, +15]. The control's timing is
  +20 [-1, +43]. In 2022-2023 random picks with the same brakes did as well (+26 on average, against +26).
- The gain is the BTC trend brake, an idea already seen to work in these same years (`daytrade-decisions.md`),
  so these periods cannot confirm it. The control was looked at after version 4 and counts as a seventh look.

Control script: `daytrade-advice/v4-control.py`.

## Ranking 30 futures against each other (2026-12-23): fails

Program `research/ranking.py`, rules fixed first. Net per unit traded, after costs and real funding.

| Rule | 2022-2023 | 2022 | 2023 | Before costs | 2020-2021, for information |
|---|---|---|---|---|---|
| Buy the weakest of the day, short the strongest, 1 day | -19.0 bps [-31.9, -7.5], 722 rounds | -19.1 | -18.9 | -0.4 | -25.4 |
| Buy the strongest of 21 days, short the weakest, 1 week | -24.6 bps [-108.0, +50.4], 102 rounds | -25.3 | -24.0 | -14.1 | +117.2 [+8, +235] |

The daily one has nothing to earn even before costs. The weekly one worked in 2020-2021 and stopped.

## Crowded side on 30 futures, 2022-2023: fails

Program `research/crowded.py`, rules fixed first. Net in bps per trade after costs and real funding, 97.5% interval.

| Hold | Trades | Net | 2022 | 2023 | Without best and worst 1% | Under stress |
|---|---|---|---|---|---|---|
| 8 h, day trade | 3,107 | -10.1 [-48.8, +20.1] | -14.3 | -6.5 | -4.3 | -21.6 |
| 24 h | 2,302 | +16.0 [-37.0, +66.9] | +29.8 | +4.4 | +23.4 | +4.8 |

The 8-hour version loses. The 24-hour one is positive but far from distinguishable from luck, and turns to -8.7 with an
opposite BTC position: part of it was simply being long. 31,208 of 31,348 files; the 140 missing are open-interest days,
almost all ICP (2021-12 to 2022-03) and LUNA (its crash, 2022-05), where no signal could exist.

## Trained day-trade model on 30 futures, 8 h (2026-12-23): fails

The one test promised in `robots-protocol.md` that had never been written or run at 30-coin scale:
a cross-sectional LightGBM learner on hourly inputs with funding and open interest. Protocol
`daytrade-futures-ml.md` (60 features, fixed LightGBM, quarterly walk-forward with 8-hour label
embargo, 3 long + 3 short of the 30 monthly futures, 8-hour hold, 8/11 bps per side plus real
funding). Development 2022-07 to 2023-12, one run, 9,876 trades, 79 weeks:

| Metric | Result |
|---|---:|
| Gross per trade | +5.98 bps |
| Net per trade | -13.75 bps (97.5% interval [-19.10, -8.50]) |
| 2022-H2 / 2023 net | -10.88 / -15.20 bps |
| Trimmed (best and worst 1% removed) | -11.02 bps |
| Stress 15 bps per side, lower bound | -30.29 bps |
| Rank correlation prediction vs relative return | +0.027 |
| Random 3+3 control mean | -19.13 bps |

It has a small positive ranking signal (rank correlation positive in all six quarters; top
decile against bottom about +12.9 bps gross) but costs are about 19 bps. All seven pass marks
except beating the random control fail. **The sealed period stays closed and the day-trade robot
stays off; no second version is tried on 2022-2023.** Details: `daytrade-futures-ml-results.md`.

## The one confirmation, 2025-08/09 to 2026-10 (run once on 2026-12-23)

Program `research/confirm.py`, rules fixed first, full output in `daytrade-advice/confirm-kept.txt`. It first reproduced the
published 2019-2023 numbers. Intervals of 97.5%.

| Rule | Result | Beyond its comparison | Without the best 1% of days | Worst fall | Verdict |
|---|---|---|---|---|---|
| BTC trend | +4% a year | +15 [-12, +44] | +0.03 | -17% | **To paper money, "in test"** |
| 30-coin list, same brakes | -10% a year | +7 [-31, +48] | -8.4 | -33% | Not used: BTC alone was better |
| Weekend trend | -9% a year | -2 [-36, +33] | -17.4 | -27% | Dropped |
| Funding carry | -63% in the first year measured | -92 [-199, +14] | -111 | -77% | Dropped |

- **BTC trend passed by a hair and is not proven.** Without 4 of its 424 days the advantage is zero. Holding the same share of
  BTC lost 9% a year with a fall of 26%.
- **Funding carry** still collected funding (+114 points a year) but price moves of the coins cost 196. A lesson on why
  the archive numbers of 2020-2021 must not be trusted.
- Every one of the 20,831 kept futures files was downloaded and verified. These months are now used up for these ideas.
- No day-trade rule has passed any test so far.

## Fee check and confidence filter on the day-trade learner (2026-12-24): all four fail

Protocol `daytrade-round2.md`, program `research/daytrade_round2.py`, result
`daytrade-round2-results.md`. Binance USD-M VIP 0 fees are 2 bps maker / 5 bps taker per side
(1.8 / 4.5 with the 10% BNB discount). The old 8/11 bps/side were 5 bps taker fee plus 3/6 bps
assumed slippage. Re-scored at the fee alone (5 bps/side, zero slippage), all six prior variants
still lose (`top_one` -1.24, `rank_objective` -2.09 bps/trade); maker 2 bps/side would give
positive means for some but assumes fills and is not proven.

Four pre-registered confidence-filter variants on frozen predictions (top-half/top-quarter
predicted spread within each quarter; base cost 6 bps/side = 5 bps taker + 1 bp slippage; 99.5%
intervals for 10 looks):

| Variant | Trades | Gross bps | Net @6/side | 2022-H2 / 2023 | Worst dd | Pass |
|---|---:|---:|---:|---|---:|---|
| rank_quarter | 2,262 | +5.86 | -4.39 | -3.33 / -4.84 | -35.5% | fail |
| rank_half | 4,482 | +9.42 | -0.96 | +2.69 / -2.74 | -51.5% | fail |
| base_quarter | 3,042 | +5.75 | -7.94 | -5.51 / -8.95 | -38.3% | fail |
| base_top1_half | 1,688 | +15.97 | +2.94 | -12.28 / +10.18 | -43.2% | fail |

`base_top1_half` (baseline 1 long + 1 short, only top-half predicted spread, trimmed +8.13) is the
first positive-mean variant at corrected taker cost, but fails the 99.5% lower bound
[-22.03, +26.76], two halves, stress (-32.03 bps) and drawdown (-43.2%). All four fail; the
sealed 2024-01 to 2025-05 period stays closed and day trade stays off.

## Optimization round on the 30-futures day-trade learner (2026-12-23): all six fail

Program `research/daytrade_experts.py`, protocol `daytrade-experts.md`, result
`daytrade-experts-results.md`. After the baseline -13.75 bps/trade, six pre-registered variants
were tried on the same 2022-07 to 2023-12 development walk-forward (six looks, 99.17% intervals):
small trees (+5.74 gross, -14.87 net), depth-2 trees (+1.77, -18.86), lambdarank ranking (+6.49,
-10.97), four-expert regime MoE (+7.24, -12.78), two-expert cost-tier MoE (+0.74, -19.41), and
top-one concentration (+9.61, -10.13; 3,292 trades). `top_one` predictions match the baseline
exactly. All six net negative and lose in both halves; the best gross (+9.61) is still about half
the ~19 bps round-trip cost. Every variant fails; the sealed 2024-01 to 2025-05 period stays
closed, day trade stays off, and no more tuning is tried on 2022-2023.

## Portfolio-aware hold test on the day-trade learner (2026-12-24, look 11): fail

Protocol `daytrade-hold.md`, program `research/daytrade_hold.py`, result
`daytrade-hold-results.md`. Re-tested the frozen `rank_objective` predictions with continuous
positions: target equity/6 notional per leg, trade only the signed quantity delta at each 8 h
open, pay 6 bps/side on traded notional (stress 11 bps/side), real funding, forced exits on
missing exit opens (6), final liquidation. 1,646 slots, 79 weeks, 15,448 delta leg orders,
mean turnover 1.147x equity/slot.

| Cost | Gross + funding | Fees | Net bps/slot | 99.55% interval | Compounded | Worst dd | Pass |
|---|---:|---:|---:|---|---:|---:|---|
| Base 6 bps/side | +7.91 | 6.89 | **+1.02** | [-6.55, +8.41] | +8.41% | -49.19% | fail |
| Stress 11 bps/side | +7.91 | 12.64 | **-4.73** | [-12.35, +2.77] | -57.91% | -70.27% | fail |

Delta rebalancing recovered about 5 bps versus the old full round-trip simulation (-4.09 net at
6 bps/side) and beats the matched random control (97.5th percentile -5.18 bps), but fails the
99.55% lower bound, 2023 (mean -0.51 bps/slot, compounded -10.82%), stress and the -40%
drawdown limit. Per protocol the day-trade line retires, the sealed period 2024-01 to 2025-05
stays closed, no more tuning is done on 2022-2023, and no order-book recorder is started from
this branch.
