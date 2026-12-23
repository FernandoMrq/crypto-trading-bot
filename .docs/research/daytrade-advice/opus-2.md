# Day-trade robot: Opus 5.6, second answer

**[M]** measured, **[S]** sourced, **[O]** opinion. **[X]** my exploratory calculation on the 2022-2023 futures data. 100 bps = 1%.

## 1. Attack

- **Astra:** the buyer confirmation adds almost nothing: +2.4 bps before costs with it, +0.9 without, cost 22 [M: screen.txt].
- **DeepSeek:** its kill number is noise. With its own spread (100 bps) and 300 trades, an idea worth exactly zero still beats +5 bps about 19% of the time.
- **Me:** I said about 330 trades prove 20 bps. Wrong: coins fall together. The 317 "crowded side" trades could only reliably detect about 90 to 140 bps [X].

**Gaps in the screens.** I found no leak.

- **The self-check is too easy.** It feeds the engine +147 bps. That proves accounting, not sensitivity.
- **Resampling unit:** 24 h trades cross days, so weeks fit better. By week: +32.8 [-28.5, +96.8] [X]. Still not proven.
- **Cost:** 1 bp of slippage is too cheap for entries during crashes (F2).

**What changed my mind.** "Crowded side" looks like buying crashes, not an edge [X]:

- One SOL trade (10 Nov 2022, FTX collapse, +74%) supplies 23 of the 32.8 bps.
- Longs earn +51.8, shorts lose 7.8.
- ETH, SOL and XRP with an opposite BTC position: **-2.4** [-57, +56].

## 2. Strategies still worth a test

| # | Rule | Who pays | Gain before costs / cost | Development sample | Killed if |
|---|---|---|---|---|---|
| 1 | **Rank coins, 1 day.** 00:00 UTC, 30 coins: buy the 6 weakest of the last 24 h, short the 6 strongest, hold 24 h | Traders in a hurry | 5 to 15 / about 18 per position [O] | about 700 days, 8,000 positions | Lower bound at or below 0 |
| 2 | **Rank coins, 1 week.** Mondays: buy the 6 strongest of 21 days, short the 6 weakest, hold 7 days | Late followers | 30 to 80 / about 18 [O] | about 100 weeks, 1,200 positions | Same |
| 3 | **Crowded side, many coins, BTC hedge** (section 4) | Leveraged traders forced out | 0 to 30 / 28 to 34 [O] | about 2,000 trades [O] | Same |
| 4 | **Funding collected with a hedge.** Hold spot BTC and ETH, short the future | Leveraged buyers | see below | 2 years, 2 coins | Below a safe dollar yield |

- **Day trade?** 1 and 3 are borderline (24 h). 2 and 4 are not.
- **Data:** free Binance archive.
- **On 1:** a 2026 preprint finds 15-minute reversal on Binance, but the gain peaks near 1.3 bps against a cheapest cost of 5 [S: [arXiv](https://arxiv.org/pdf/2608.21888)].
- **On 2:** momentum is an established factor across all coins [S: [NBER](https://www.nber.org/papers/w25882)]; evidence after realistic costs is weaker [S: [Han, Kang, Ryu](https://acfr.aut.ac.nz/__data/assets/pdf_file/0009/918729/Time_Series_and_Cross_Sectional_Momentum_in_the_Cryptocurrency_Market_with_IA.pdf)].
- **On 4:** the short received 4.2% (2022) and 7.9% (2023) on BTC, 0.8% and 8.3% on ETH [X]. After one 34 bps entry and exit, and with money on both sides, that is about 3% a year. A savings product, not a robot.

**Not worth a test:**

- **Maker entries** are a discount, not a strategy. On the trend rule, filled orders earned -2.6 bps and missed ones +23.7 [X].
- **Listings** belong to the new-coin robot.
- **Calendar effects:** too many hours to try, too few days.

## 3. What to train together

| Order | Item | Input → target | Rows | It helped if | Simplest model |
|---|---|---|---|---|---|
| 1 | **Volatility, for position size** | Volatility of 1, 7, 30 days → next 24 h | 2,800 now, about 20,000 with 30 coins | Smaller worst fall at equal average exposure | Linear |
| 2 | **Many coins in one model** | Returns, volatility, funding, open interest, each ranked within the day → next-day return minus the group's | about 20,000 | Beats rule 1 after costs, by week | Ridge, then small trees |
| 3 | **Slippage** | Spread, depth, volatility, size → paid cost | 0; needs live recording | Smaller error than a fixed 1 bp | Table by coin and hour |
| 4 | **Accept or reject trades**, only after a rule passes | Volatility, funding, market fall → did the trade pay? | 317 now; wants 1,000+ | Accepted trades beat all trades, by week | Logistic, 4 inputs |

- **Item 1 works today:** trained on 2022, tested on 2023, it explains 57% of the variation against a fixed average, and cuts yesterday's-value error by 15% [X]. It controls risk; it does not create profit.

**Adds nothing [O]:**

- **Chance of hitting stop or target:** mostly volatility again.
- **Separate market-state model:** make it an input.
- **Direction and volatility in one network, or pre-training:** too few independent days.
- **Signals shared with the new-coin robot:** different market. Share recorder and cost code.

## 4. The 30-coin repeat

**Yes, once, as a cheap rejection.** I expect it to fail.

- **Coins:** each month, the 30 USDT perpetuals with the highest median daily volume of the previous month, listed for 90+ days. Include dead coins: the archive still has LUNA to May 2022, SRM and FTT [M: archive listing]. **Exclude BTC, ETH, SOL and XRP**, where the idea was found.
- **Rule:** F1 thresholds, 24 h, size by past volatility, opposite BTC position, funding converted to an 8 h rate.
- **Costs per side:** 5 bps fee plus 3 slippage (volume ranks 1 to 15) or 6 (16 to 30); BTC leg 6; real funding on both. Trading halt: exit at the last price minus 1%.
- **Resampling:** whole weeks, all coins together.
- **Looks:** one.
- **Pass:** 95% lower bound above 0, both years positive, and still positive without the best and worst 1% of trades.
- **Sensitivity check first:** add an artificial 30 bps to random entries and report how often the test sees it. I guess it needs about 45 [O].

## 5. My vote

1. **Rank coins:** rules 1 and 2 plus the ridge model, trained on 2022 and tested on 2023. Three looks, corrected for three. Most independent bets, and the fairest chance for a trained model.
2. **Crowded side**, as in section 4. Same download, one look.

Each should fit in one day [O].

**Stop if** no look has a corrected lower bound above zero after costs. Then the robot stays off and the sealed period stays closed. If one passes, open the sealed period once, for that one only.

**Probability that this ends in a day-trade robot that beats its costs in the sealed period: 3%.**
