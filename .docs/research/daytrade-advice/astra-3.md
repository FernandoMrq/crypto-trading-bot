# Astra · Round 3

**M** measured where named. **E** exploratory local calculation. **S** linked source via direct web search. **O** opinion, including proposals and probabilities.

## 1. Had I considered these?

**M** My `astra-1.md` and `astra-2.md` establish prior scope. **O** My votes today follow.

- **Weeks-long trend** — No. Promote weekly momentum to first research priority.
- **Swing** — No. Shelve it given 42 trades across three samples [M, `classic.txt`].
- **Breakout** — Considered compression through the shared screen. Retire the hourly version.
- **Mean reversion** — Yes, forced-selling rebounds. Neither RSI nor Bollinger rescues the case.
- **Scalping** — Rejected short horizons early. Still out.
- **Grid** — No. All three periods lost money [M, `classic.txt`]. Stop.
- **Cross-exchange arbitrage** — No. Require synchronized executable prices, prefunded balances and rebalancing costs before testing.

## 2. Attack the numbers

**M** `classic_screen.py:report` averages hourly returns, implicitly restoring equal weights every hour for free. Its “hold” changes membership and weights. “Timing” sums arithmetic differences against each coin’s realized average exposure. Neither measures compounded wealth versus fixed BTC units. `old` uses base volume, `recent` quote volume, silently changing the breakout test. Terminal exits enter trade statistics but their fees fall outside `net[b:e]`.

**M** `classic-check.txt` reports 1.2% and 2.4% nonpositive bootstrap draws for channel and momentum. **O** Neither clears even a one-sided 5%/9 = 0.56% screen, before counting the pooling decision. Weekly redraws break multiweek trends. Four surviving coins in a long-only bull market exaggerate generality. **M** Channel timing fell from +49.5 to −9.9 percentage points/year across A to C. Keep momentum alone.

## 3. Attack the text

- **S** [CTREND, 2025, table 9](https://www.cambridge.org/core/journals/journal-of-financial-and-quantitative-analysis/article/trend-factor-for-the-cross-section-of-cryptocurrency-returns/4C1509ACBA33D5DCAF0AC24379148178) combined price and volume across 3,000+ coins in 2015–22. Weekly top-minus-bottom quintiles survived modeled costs of 30 bp long and 40 bp short. [Han, Kang and Ryu, revised 2026](https://ssrn.com/abstract=4675565) found stronger individual trends than relative momentum. Daily shocks liquidated some portfolios despite positive arithmetic means. **O** Neither proves our weekly cash switch.
- **S** [AdaptiveTrend, 2026, table 5](https://arxiv.org/pdf/2602.11708) favored six-hour bars over hourly within a selected perpetual portfolio with trailing stops and asymmetric exposure. [Brazil’s 97% loss figure](https://ssrn.com/abstract=3423101) concerns equity futures traders persisting over 300 days.
- **O** No universal winner or permanent liquidity order. Measure depth at order size. A 1% risk budget cannot cap gaps or correlated losses. **E** With a 1% stop, 2% target and 0.22% round trip, break-even rises from 33.3% to 40.7% (1.22/3).
- **S** For Brazilian residents, [Receita 2026](https://www.gov.br/receitafederal/pt-br/centrais-de-conteudo/publicacoes/perguntas-e-respostas/dirpf/p-r-irpf-2026-v1-00-2026-04-23.pdf#page=306) aggregates domestic crypto disposals including [swaps](https://normas.receita.fazenda.gov.br/sijut2consulta/link.action?antigo=1&idAto=122341). Above R$35,000/month, full gains face [15–22.5% progressive rates](https://www.gov.br/receitafederal/pt-br/assuntos/meu-imposto-de-renda/pagamento/ganhos-de-capital/aliquotas). [Foreign custody or trading and asset classification matter](https://www.gov.br/receitafederal/pt-br/assuntos/meu-imposto-de-renda/preenchimento/manual-mir/situacoes-especificas). Qualifying foreign investments pay [15% annually on realized income with eligible documented loss offsets](https://www.planalto.gov.br/ccivil_03/_ato2023-2026/2023/lei/l14754.htm), without that exemption.

## 4. Slow trend versus day trade

**O** Shift research to BTC trend. Simpler execution, still punishing.

**E** Local `binance-spot-1h-dev`, 2 October 2017 through December 2023, BTC alone, weekly 28-day rule, 11 basis points each side including final sale, idle cash earns zero. Fixed units bought once. Matched allocation solved retrospectively for the same 54% average wallet exposure.

| Wallet | Annualized | Worst fall | Longest underwater |
|---|---:|---:|---:|
| Trend, 34 trades (5.4/year) | +80% | −74% | 18 months |
| Full BTC | +44% | −84% | 35 months |
| Half initially | +31% | −73% | 35 months |
| Matched, 25.2% initially | +20% | −65% | 35 months |

**E** Restarting in 2022 through 2023, trend gained 92% total versus −9% full and −5% matched. **O** Encouraging, still selected retrospectively. The smaller holding suffered a shallower long-sample fall.

## 5. AI

**E** About 326 weeks, only 81 disjoint four-week windows and 34 trades. **O** Independence is unknown. Train only linear regression of next week’s log realized variance on trailing one- and four-week equivalents. Walk forward against repeating last week. Require lower forecast error and smaller drawdown at matched exposure after resizing costs. Skip direction, trade vetoes and neural nets.

## 6. Vote [O]

1. BTC spot, Monday 00:00 UTC, hold iff prior 28-day close return positive. Execute next available open. Charge 11 bp each side, stress 15. Require positive stressed compounded excess over matched fixed BTC in A, B and C.
2. Crowd unwind. Every five minutes require one-bar-delayed 24-hour open-interest growth above its 80th percentile. Buy bottom-decile settled funding, short top-decile, previous 60 full days. Delay one bar, enter before 16:00 UTC, hold eight hours, no overlap per coin.
3. At midnight rank trailing 24-hour returns. Buy top six, short bottom six equally from 00:05 to 08:05 UTC.

For both 2022–23 USDT futures tests use monthly top 30 by prior month's quote turnover outside original four, 60 days’ history, retain delistings. Charge 10 bp/side, stress 15, include actual funding throughout. Require 400 trades or baskets and positive stressed results both years and without best week.

Three looks. Require positive stressed lower bound at 1.67th percentile across 20,000 joint calendar block redraws, eight weeks for trend, one for futures. Measure pooled log wealth difference for trend, average net per trade or basket otherwise. Recompute exposure each draw. None qualifies today. Open once only for first passer, requiring positive one-sided 95% lower bound.

**O · Slow trend beats exposure-matched fixed BTC after costs — 45%.**  
**O · Any day-trade robot reaches the sealed test and beats zero net — 3%.**
