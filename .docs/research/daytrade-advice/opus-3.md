# Day-trade robot: Opus 5.6, third answer

**[M]** measured in the named file, **[X]** my exploratory calculation on the development data, **[S]** sourced, **[O]** opinion. "Timing" = yearly gain beyond holding the same average amount.

## 1. Had I considered these?

| Strategy | Rounds 1 and 2 | Now |
|---|---|---|
| Trend over weeks | Dismissed on 17 months of data. **My mistake** | Yes, the best candidate |
| Swing | No | No: 42 trades in all [M: classic.txt] |
| Breakout | Not tested by me | No: nothing since 2022 |
| Mean reversion | Yes, after forced selling | No: loses |
| Scalping | Yes, rejected | No: -11 bps per trade, cost 12 |
| Grid | No | No: earns small, keeps the falls |
| Arbitrage between exchanges | Skipped without a test | No: needs money on both sides and speed [O] |

## 2. Attack on the numbers

I found no coding error. The trend result survives, but weaker than it looks.

**Against it [X]:**

- **Lucky weekday.** The 28-day rule decides on Mondays. Averaged over all seven weekdays, 2025-26 falls from +10.8 to **+1.2**.
- **It fades.** Since 2022 the 20-day-high rule gives **+0.5** [-26, +28]: dead. The 28-day rule, averaged over weekdays, gives +13 [-13, +39].
- **Few winners.** Without the best 10 of 151 trades, the mean falls from +2,099 to +54 bps. The median trade loses 2.6%.
- **Four coins count as 1.4.** Their weekly correlation is 0.61. All four are survivors.

**For it [X]:**

- **Neighbours agree:** 14, 21, 28, 42 and 56 days give +17 to +26. But 84 days gives zero.
- **Placebo:** shifting the positions in time matches the 28-day rule 1.0% of the time, 8.5% after correcting for 7 rules (20-day high: 0.5% and 2.5%).

**Not proven.**

## 3. Attack on the text

- **"Over 3,000 coins, survives costs": now disputed.** The paper is [CTREND](https://www.cambridge.org/core/journals/journal-of-financial-and-quantitative-analysis/article/trend-factor-for-the-cross-section-of-cryptocurrency-returns/4C1509ACBA33D5DCAF0AC24379148178): machine learning that ranks coins weekly, not BTC trend. A [November 2026 preprint](https://arxiv.org/pdf/2611.01951) audited its code and found future information. Corrected, the weekly gain falls from 4.07% to 0.05% before costs [S].
- **"Momentum portfolios liquidated":** [Han, Kang, Ryu](https://acfr.aut.ac.nz/__data/assets/pdf_file/0009/918729/Time_Series_and_Cross_Sectional_Momentum_in_the_Cryptocurrency_Market_with_IA.pdf). They model futures and margin. They find trend per coin strong, ranking coins weak [S, abstract only]. Unleveraged spot cannot be liquidated.
- **"6-hour windows":** probably [AdaptiveTrend](https://arxiv.org/pdf/2602.11708), a trading firm's preprint. Its own numbers clash: 40.5% a year for three years is about 177%, yet its chart text says about 140% [S]. *It covers 2024, so I saw summary figures from the sealed period.*
- **"33% of wins":** true before fees. With a 1% stop, 2% target and 0.22% cost, it is **41%** [calculated].
- **"Compare with holding BTC":** incomplete. Compare a half-invested robot with half the BTC.

**Tax: mostly right.**

- **National exchange:** exempt up to R$ 35 thousand sold per month, all coins added; above that, 15% to 22.5% [S: [Exame](https://exame.com/future-of-money/mp-1-303-com-rejeicao-na-camara-tributacao-de-criptos-nao-vai-subir-em-2026-veja-regras-atuais/)].
- **Abroad:** 15% on the yearly result, no exemption, and losses offset gains abroad [S: [Law 14.754, arts. 2, 3, 9](https://www.planalto.gov.br/ccivil_03/_ato2023-2026/2023/lei/l14754.htm)].
- **Missing:** the 17.5% flat rate (MP 1.303) lapsed; the official text says "vigência encerrada". The DeCripto report started in July 2026 [S: [Receita](https://www.gov.br/receitafederal/pt-br/assuntos/orientacao-tributaria/declaracoes-e-demonstrativos/criptoativos/decripto)].
- Ask an accountant whether Binance counts as abroad.

## 4. Slow trend against day trade

**Add it as a separate paper robot, not as day trade.** Its timing is positive in all three periods, but unproven.

BTC only, 28-day rule [X]:

| | Rule | Fixed BTC, same average (about half) | 100% BTC |
|---|---|---|---|
| Per year, 2017-21 / 22-23 / 25-26 | +102 / +39 / -6% | +54 / +2 / -11% | +85 / -5 / -22% |
| Worst fall | -74 / -32 / -26% | -61 / -40 / -33% | -84 / -67 / -54% |
| Longest under water, months | 18 / 11 / 15 | 34 / 20 / 13 | 36 / 21 / 13 |

**What the user would feel:** about 6 trades a year per coin, most of them losing, and more than a year under water. The fall is smaller than full BTC, but **not reliably smaller than holding half**, which needs no robot.

## 5. Trained AI on top

- **Independent examples:** 151 trades on correlated coins are worth about 50 [X].
- **Train:** volatility, for position size (thousands of daily rows). Judge it by worst fall at equal average exposure.
- **Do not train:** a model that accepts or rejects trades, the best lookback, market state, or a network.
- **Instead of choosing a lookback:** average 14, 28 and 56 days.

## 6. My vote

| # | Test | Costs per side | Looks | Pass |
|---|---|---|---|---|
| 1 | **Trend on 30 other coins**, spot 2018-2023, chosen monthly by past volume, dead coins included, original four excluded (LUNA's name was reused after its 2022 collapse: split it). Average of 14, 28, 56 days and all weekdays | 16 bps | 1 | Timing lower bound above 0, and positive since 2022 |
| 2 | **Rank 30 coins**, futures 2022-23: 1 day (buy weakest), 1 week (buy strongest). No model until a rule passes | 8 to 11 bps plus funding | 2, corrected | Lower bound above 0, both years positive |
| 3 | **Crowded side**, 30 coins, BTC hedge, 24 h | same, plus 6 for BTC | 1 | Same |
| 4 | **Volatility sizing** on fixed BTC | 11 bps | 1 | Smaller worst fall in all three periods |

All resample whole weeks. Section 3 lowers my hopes for the weekly ranking.

**Sealed period: only for test 2 or 3.** Not for the trend:

- 74 weeks carry an error of about ±22% a year. A true +13% would pass only about 9% of the time [X].
- Everyone roughly remembers Bitcoin's 2024, so it is not really sealed for a BTC rule.

If test 1 passes, run it forward on paper.

**Slow trend beats a fixed amount of BTC with the same average exposure, after costs, in the sealed period: 55%.**
**Any day-trade robot beats zero there: 3%.**
