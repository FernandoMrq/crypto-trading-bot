# Day-trade robot: decisions, advice and tests so far

Record of 2026-12-23. Raw material (briefs, first answers of the three advisers, screen rules, scripts
and full result tables) is in `daytrade-advice/`. Second-round answers are added there as they arrive.

## Decided by the user

| Decision | Detail |
|---|---|
| Focus | A new day-trade robot |
| New-coin robot | Stays as one of the robots, paused; do not restart it without asking. The collector keeps running, so paused days can be replayed |
| App | Must let the user choose which robots are on and how each one operates |
| Money | Paper only; the "Ligar" real-money button stays visible and locked |
| Display | USDT/BNB selector, candle charts, estimated against simulated against real results, API response time |
| Wallet | Starting value and reset |
| Platform | This Linux machine only |

## Proposed, waiting for the user

1. Build the several-robots screen now (does not depend on the day-trade result).
2. Repeat the "crowded side" idea on about 30 coins, 2022 and 2023.
3. If it passes, open the sealed period (2024-01 to 2025-05) once.
4. If that passes, run it on paper money; if it fails, the day-trade robot stays off.

## Rules fixed for the research

- 2024-01 to 2025-05 is sealed: not downloaded and not looked at until rules, costs and the ending number are frozen.
- November and 1 to 20 December 2026 were already used as a test. June 2025 to October 2026 and 2022 to 2023 are development.
- Costs: spot 11 bps per side; futures 6 bps per side plus the real funding.
- Rules and the pass mark are written before the result is seen, and every look is counted.

## Tests so far (100 bps = 1%)

| Test | Period | Result after costs |
|---|---|---|
| Long-only model on 1m candles (`daytrade-scenarios.md`) | Nov to 20 Dec 2026 | -28.6 per trade, -6.6 before any cost, 601 trades |
| Spot rules, 20 combinations | Jun 2025 to Oct 2026 | All negative. Best before costs: BTC leads the others, +5.5 against a cost of 22 |
| Futures rules and a small model, 16 combinations | 2022 and 2023 | None passes. Model -27.9, rank correlation about zero |
| Crowded side unwinds, held 24 h | 2022 and 2023 | +32.8 [-55.7, +132.6], 317 trades, positive in both years: not proven |
| Check of the test itself (engine given the answer) | 2022 and 2023 | +134.7, passes as it should |

## Where the three advisers agree (Astra 6.3, Opus 5.6, DeepSeek Flash 4.1)

- No realistic retail edge at 1 to 60 minutes with this data.
- No GPU now. It may pay later for a sequence model on raw order-book data, after a simple model shows an edge there. Never for live decisions.
- Do not spend on speed: Binance answers from here in about 0.27 s, enough for trades of hours.
- One wallet and one switch per robot. Off means no new entries; open positions close by their rules.
- First screen: the list of robots. Real money locked. Changing a rule starts a new test.

## Where they differ

| Topic | Astra | Opus | DeepSeek |
|---|---|---|---|
| Market | Spot, BTC and ETH | Futures, both sides, 4 coins | Spot, 4 coins |
| Hold | 90 min | 4 to 24 h | 30 to 240 min |
| First idea | Rebound after forced selling | Crowded side unwinds | Rebound after forced selling |
| Clean test | January to June 2027 | Sealed 2024-01 to 2025-05 | January and February 2027 |
| Ends if | Lower bound at or below 0 | Same, with 400+ trades | Mean at or below +5 bps after 300 trades |
| Controls | Fixed test, copy to change | 3 presets and 4 fields | 3 presets and an advanced section |

## Known limits

- One adviser cites a report that Binance does not offer derivatives directly to Brazilian residents. It does not block paper tests, but it may block real use.
- No order-book history exists for free; it has to be recorded live from the day we start.

## Second round of the debate (2026-12-23)

Answers: `daytrade-advice/{astra,opus,deepseek}-2.md`. Question: `daytrade-advice/round2.md`.

**The crowded-side result is weaker than the table above suggests** (`daytrade-advice/f1_check.py`):
one SOL trade opened on 2022-11-10 is 71% of the summed net gain. Mean net per trade over 24 h:
+32.8 with all 317 trades, +9.4 without the best one, -16.4 without the best five. Opus measured
-2.4 [-57, +56] for ETH, SOL and XRP with an opposite BTC position, so it looks like buying crashes.

Corrections to the screens: resample whole weeks, not days; use more slippage in crashes; never fill
on a copied price; add a sensitivity check with a small artificial gain. DeepSeek reported a funding
off-by-one; checked, not an error: a 24 h trade is charged exactly the settlements after its entry bar.

| Topic | Result of the debate |
|---|---|
| Next tests | All three want the crowded side repeated on about 30 coins; all three want some ranking of coins against each other. Opus puts ranking first, Astra and DeepSeek the crowded side |
| Ranking rule | Differs: Opus 1 day (buy the weakest) and 1 week (buy the strongest); Astra 8 h (buy the strongest); DeepSeek 1 week by funding |
| Coins | Chosen month by month from past volume, dead coins included. Astra and Opus exclude BTC, ETH, SOL and XRP, where the idea was found |
| Train first | Volatility, for position size (Opus: trained on 2022, explains 57% of 2023 variation). Controls risk, does not create profit |
| Train next | One model over many coins, predicting which beats the group (Opus and DeepSeek; Astra pools coins only for the volatility model) |
| Train only after a rule passes | A second model that accepts or rejects trades (needs 1,000+ trades; 317 exist) |
| Train only after recording the book | Slippage |
| Not worth it | Direction-only model, market-state model by itself (DeepSeek: low priority), pre-training on long history, sharing weights with the new-coin robot |
| Stop rule | If neither test has a corrected lower bound above zero after costs, the sealed period stays closed and the day-trade robot stays off |
| Chance of a day-trade robot that beats its costs | Astra 3%, Opus 3%, DeepSeek 5% |

Recommendation: run ranking and crowded side on the same 30-coin download, 2022 and 2023 only,
with rules and pass mark written first. Waiting for the user's go.

## Classic strategies (2026-12-23)

The user brought a text on the most used strategies. Rounds 1 and 2 had covered breakout, mean
reversion, scalping and short trend; grid, RSI/Bollinger swing and trend over weeks with a long
history had not been tested. Textbook parameters, rules fixed first (`daytrade-advice/classic.md`),
9 rules, spot BTC/ETH/SOL/XRP, 2017 to 2023 and June 2025 to October 2026; results in
`daytrade-advice/classic.txt` and `classic-check.txt`. "Timing" is the yearly return beyond holding
the same average amount.

| Rule | Timing, 2017-21 / 2022-23 / 2025-26 | Reading |
|---|---|---|
| 28-day momentum, weekly | +26 / +30 / +11 | Positive in all three, no single interval excludes zero: not proven |
| 20-day high, 10-day low | +50 / +8 / -10 | Good only in the first period |
| 50/200-day average | +3 / +3 / -2 | Nothing |
| Hourly breakout with volume | +17 / -5 / +2 | Nothing |
| Swing, RSI inside a trend | -4 / -3 / +4 | Too few trades (42) |
| Hourly Bollinger | -58 / -63 / -44 | Loses clearly |
| Hourly RSI | -7 / -19 / -15 | Loses |
| Grid, 1% steps | -65 / -42 / -16 | Loses; its simulator was checked on a trendless price (loses only its fees) |
| 5-minute scalping | -252 (2022-23) | -11 bps per trade against a cost of 12 |

By the fixed pass mark none passes. Pooled after the fact, the first two give +25 [+0.4, +49] and
+28 [+4, +53] a year, chosen among 9 rules.

## Third round of the debate (2026-12-23)

Answers: `daytrade-advice/{astra,opus,deepseek}-3.md`. All three drop swing, hourly breakout, RSI and
Bollinger, scalping, grid and arbitrage between exchanges. All three would move the first effort, or a
separate robot, to slow trend, and none calls it proven.

Defects found in `classic_screen.py`: coins are rebalanced every hour for free; the Monday decision was
lucky; weekly blocks are short for positions that last weeks; four surviving coins; breakout volume is in
coin units for 2017-2023 and in dollars after. Rechecked without free rebalancing and averaged over the
seven weekdays (`trend_check.py`, `trend-check.txt`), 28-day rule:

| | 2017-21 | 2022-23 | 2025-26 |
|---|---|---|---|
| BTC: rule / fixed BTC with the same average exposure / full BTC, per year | +99 / +42 / +81% | +8 / -3 / -5% | -7 / -13 / -22% |
| BTC: worst fall, same order | -69 / -57 / -83% | -44 / -43 / -67% | -31 / -33 / -53% |
| Four coins: rule / fixed / full, per year | +102 / +51 / +99% | +40 / -10 / -15% | -4 / -12 / -23% |

So it beat the fixed amount in the three periods, with about the same worst fall, and still lost money in
the last one. Not proven: chosen among 9 rules.

Evidence behind the text: the 3,000-coin study is CTREND, which ranks coins weekly with machine learning,
not a trend rule on BTC. A November 2026 preprint (arXiv 2611.01951, abstract checked) says its weekly gross
return falls from 4.07% to 0.05% after all corrections; correcting only the future information leaves 4.25%,
so Opus's summary of the cause is too simple. This lowers hopes for the weekly ranking test.

Tax, as sourced by Opus and Astra: national exchange exempt up to R$ 35 thousand sold per month, then 15% to
22.5%; abroad 15% on the yearly result with no exemption. Whether Binance counts as abroad needs an accountant.

| | Astra | Opus | DeepSeek |
|---|---|---|---|
| First test | BTC weekly trend | Trend on 30 other coins, 2018-2023 | Crowded side, 30 coins |
| Slow trend beats the same amount of BTC held | 45% | 55% | 30% |
| Any day-trade robot beats zero | 3% | 3% | 3% |

Opus read a paper with summary figures that cover 2024, part of the sealed period (disclosed). Nobody
opened the sealed data. Opus argues the sealed period is no real test for BTC trend: too short and
remembered by everyone; if trend passes on other coins, test it forward on paper.

Recommendation, waiting for the user: three robots in the app (new coins, paused; slow trend, paper after its
test; day trade, off until a test passes). Test order: trend on 30 other coins, then ranking, then crowded side.

## Review of 2026-12-23: day-trade ledger after all tests

The user asked to review everything and continue building a day-trade robot that works without
overfitting, training on historical data. This is the complete ledger and the last pre-registered
test (`daytrade-futures-ml.md`, result in `robots-results.md` and `daytrade-futures-ml-results.md`).

| Test | Data | Result after costs | Verdict |
|---|---|---|---|
| 1m LightGBM, 4 majors, 5/15/60 min | spot, Nov–Dec 2026 frozen test | -28.6 bps/trade [-41.0, -14.5], gross -6.6, 601 trades | no edge |
| 20 spot rules (rebound, squeeze, lead-lag, US open, trend) | 2025-06 to 2026-10 | all negative; best gross +5.5 vs 22 cost | fails |
| Futures rules F1/F1b/F2/F3/F3b + one 4-coin tree model | 2022-2023, 5m | F1 8 h -10.1 [-48.8,+20.1]; 24 h +16 [-37,+67]; model -27.9; control with the answer +134.7 | fails |
| 9 classic rules (trend, swing, breakout, RSI, Bollinger, grid, scalping) | 2017-2023 + 2025-2026 | 28-day weekly momentum timing +26/+30/+11 but not significant; day-trade rules lose; scalping -11.1 bps/trade over 18k trades | fails mark |
| Ranking 30 futures (1 day reversal, 1 week momentum) | 2022-2023 | -19.0 [-31.9,-7.5] / -24.6 [-108,+50] bps/day or week | fails |
| Crowded side on 30 futures, 8 h / 24 h | 2022-2023 | -10.1 [-48.8,+20.1] / +16.0 [-37,+66.9]; 24 h -8.7 against BTC hedge, one SOL trade = 71% of gain | fails |
| Funding carry, weekend trend, spot/perpetual hedge, V4, new-coin Rule A | 2025-08/09 to 2026-10 or 2017-2023 | carry -63%/first year; weekend -9%; hedge 0.9%/yr; V4 adds nothing over brake; Rule A used future snapshots | dropped |
| Slow trend and all-strategies daily learner | 2018-2023, 2025-2026 | slow trend fails mark; learner weak (rank corr ~0.02); V4 = BTC trend brake | not proven |
| BTC daily trend + volatility cap | 2025-09 to 2026-10, once | +4%/yr, fall -17%, without best 4 days ~0 | goes to paper, "in test"; not day trade |
| **New: 30-futures cross-sectional LightGBM, hourly, 8 h hold, 60 features** | **2022-07 to 2023-12, 1 run, 9,876 trades** | **gross +5.98, net -13.75 bps/trade [-19.10, -8.50]; rank corr +0.027; decile spread +12.9 gross vs ~19 cost; beats random by 5.4 bps but loses** | **fails** |

The new test was the one test promised in `robots-protocol.md` and never run at 30-coin scale. It was
written before training (fixed features, model, quarterly walk-forward, 8-hour label embargo, costs,
funding, pass mark). It was run once with no tuning. It found a small real cross-sectional ranking
signal: rank correlation positive in all six quarters (+0.007 to +0.043) and top decile against
bottom +12.9 bps gross over 8 hours. Costs are about 19 bps round trip, so it loses in every quarter
(2022-H2 -10.9, 2023 -15.2 bps/trade). Per the written rule, the sealed period 2024-01 to 2025-05 was
not opened and no second version is tried on 2022-2023.

Summary: **no day-trade rule has passed any test after all rounds.** The three advisers gave any
day-trade robot 3% to 5% chance of beating costs; the evidence now agrees. The honest next options,
in order: (1) leave the day-trade robot off and keep the daily BTC trend robot in paper "in test";
(2) if day trade continues, the missing input is order-flow/book data that does not exist for free
historically, so record it live and pre-register a forward test; (3) do not search more variants on
the same years, because that is what would make the result overfitted ("viciado").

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

## Optimization round after the first learner (2026-12-23): all six fail

The user asked to train the day-trade robot further, tune trees by hand and try fast-router
specialist robots (mixture of experts). Protocol `daytrade-experts.md` fixed six variants and
their pass mark before running; program `research/daytrade_experts.py`; full result
`daytrade-experts-results.md`. Same 2022-07 to 2023-12 development walk-forward, six looks
(99.17% intervals), 8/11 bps per side plus real funding, 1,646 slots, 79 weeks.

| Variant | Gross bps | Net bps | 99.17% interval | Worst quarter | Verdict |
|---|---:|---:|---|---:|---|
| small_trees (8 leaves, depth 4) | +5.74 | -14.87 | [-22.18, -8.03] | 2022-10 -17.1 | fail |
| shallow_trees (4 leaves, depth 2) | +1.77 | -18.86 | [-26.23, -11.38] | 2022-07 -23.0 | fail |
| rank_objective (lambdarank quintiles) | +6.49 | -10.97 | [-17.97, -4.05] | 2023-01 -24.9 | fail |
| moe_regime (4 experts, 2-bit regime router) | +7.24 | -12.78 | [-19.78, -6.21] | 2022-07 -19.2 | fail |
| moe_tier (2 experts, coin cost-tier router) | +0.74 | -19.41 | [-26.73, -11.78] | 2023-10 -33.0 | fail |
| top_one (baseline predictions, 1 long + 1 short) | +9.61 | -10.13 | [-23.58, +2.55] | 2022-10 -13.1 | fail |

`top_one` reproduces the baseline predictions exactly (3,292 trades, 2 per slot) and was the best
variant on gross and net, but still loses after the ~18.9 bps round-trip cost; best gross +9.61
is far below break-even. Across all six, both long and short legs lose after costs. All variants
are negative in both halves; all quarters are negative except one positive quarter for `moe_tier`
(2022-Q4 +5.3 bps). Worst drawdowns -87.9% to -96.4%. No variant passes; the sealed period
2024-01 to 2025-05 was not opened and the day-trade robot stays off. No further tree or feature
tuning on 2022-2023; next honest levers are a conservative maker/limit fill-cost simulation or
new order-flow/book data recorded live, each under a new pre-registered protocol.

## New intraday line: forward public market-data recorder (2026-12-24)

The user confirmed the intraday work stays in this repository. The old 2022-2023 line remains
retired and the sealed period remains closed. A separate forward data line starts with protocol
`daytrade-data.md`, program `research/futures_recorder.py`, tests
`research/tests/test_futures_recorder.py`, config `config/futures-recorder.toml` and user unit
`cryptobot-futures-record.service`.

It records public Binance USD-M market data for 8 liquid coin perpetuals (`BTCUSDT`, `ETHUSDT`,
`ZECUSDT`, `SOLUSDT`, `XRPUSDT`, `DOGEUSDT`, `NEARUSDT`, `BNBUSDT`) to
`/mnt/dados/cryptobot/futures`: top-10 book levels every 100 ms, aggregated trades, mark
price/funding every 1 s, and all-market liquidations filtered to the universe. Lines are
`<local receive ms> <compact JSON>` in hourly `.jsonl.zst` files, with a 50 GB free-space guard.
The first run is one 24 h measurement (`--duration-sec 86400`) to measure bytes/day, rate, gaps
and reconnects before fixing retention or adding REST open interest/long-short polling. No new
model or strategy test runs on this data yet.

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
