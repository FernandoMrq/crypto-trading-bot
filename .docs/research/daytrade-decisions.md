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
