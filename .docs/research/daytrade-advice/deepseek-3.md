## Round 3 — DeepSeek Flash 4.1
**M** measured · **S** sourced · **O** opinion

### 1. Had you considered these?
- **Trend over weeks:** no; R1 was intraday, R2 ranking/funding. Deserves one repaired test, not deployment.
- **Swing:** no; the classic version sat in the market only 2–4% of the time and lost. No.
- **Breakout:** R1 compression breakout, failed. Classic 24h-volume breakout netted +111/+2/−1 bps per trade. No.
- **Mean reversion:** R1 rebound/fakeout. Classic Bollinger/RSI timing was negative in every period. No.
- **Scalping:** rejected on costs in R1; R3 measured −92%/y. No.
- **Grid:** absent from R1–R2; R3 shows it loses roughly its fees. No.
- **Exchange arbitrage:** never weighed; needs two venues, inventories, transfers and different fees. Not a single-exchange robot. No for now.

### 2. Attack the numbers
- **The pass mark moved after the result.** [M: `classic.md`, `classic-check.txt`] The fixed test required positive timing in A, B, C and a per-period interval excluding zero. Pooling was not the test. The pooled p is about 0.048 for each rule; after nine rules, Bonferroni p≈0.43. With nine tries, a 37% chance of one p<0.05 under the null.
- **The interval is too narrow.** [M/O] One-week blocks treat 397 weeks as independent. They are not: positions persist for weeks, coins are correlated, and trend_don has only 132 coin-trades over 7.3 years. The effective units are trend episodes and market cycles—tens, not hundreds. For trend_don, only A individually excludes zero; for mom28, none does.
- **“Timing” is not a matched-exposure portfolio.** [M: `classic_screen.py`] `net − mean(w)·r` is arithmetic attribution, not compounded, with no return on cash and no tax. A long/cash rule holds cash 55–65% of the time; a constant BTC sleeve plus CDI earns on that cash. Comparing raw CAGR with 100% BTC is therefore not the same test.
- **Cash explains the safety.** [C, from `classic.txt`] With 35–44% average exposure, a constant 35–44% BTC sleeve would have fallen about a third to a half as much as BTC—roughly 23–37%—not the 35–44% the rule suffered. Per unit of exposure, the trend rule did not reduce the fall.
- **Survivorship and universe.** [O/M] Four coins chosen today, BNB absent, SOL listed in 2020 and survived, equal weights rather than liquidity weights. Four correlated coins are not four independent paths. The A period is one bull market.
- **Code/data gap.** [M: lines 17–20, 98–105] Missing candles are silently flat-filled at the last close with zero volume; futures scalp pays no funding. Neither rescues the losers, but both weaken the numbers.

### 3. Attack the text
- **The 3,000-coin study** is Fieberg et al., *JFQA* 2025: CTREND, a machine-learning composite of price and volume across horizons for the cross-section, surviving costs. It is not a 20-day-high, spot long-only rule. [S: https://doi.org/10.1017/S0022109024000747]
- **The liquidation study** is *Time-Series and Cross-Sectional Momentum in the Cryptocurrency Market* [S: AUT PDF]: of 21 cross-sectional portfolios, five are liquidated and only six beat the market under realistic costs/swings. It does not condemn all trend.
- **The 6-hour claim** is at best the Dec-2026 JUTIF RSI/Bollinger paper: BTC only, 864 combinations, 0.30% round-trip cost; the authors admit small samples and bull bias. [S: https://doi.org/10.52436/1.jutif.2026.7.6.5927] That is not general proof.
- **Coins:** the fixed order is false. BNB is missing; SOL/XRP order changes by date and venue. “Liquidity decides” also conflicts with the equal-weight four-coin test.
- **Risk:** 33.3% break-even at 1:2 before costs is correct. But 1% must be risk, not notional; four correlated positions can risk 4%; costs and gaps push break-even higher.
- **Tax:** basically current. Domestic: R$35k exemption on total monthly sales, then 15–22.5% on the gain; foreign: 15% annual under Law 14.754/2023, no R$35k exemption; swaps are disposals. The 17.5% flat proposal is not in force. [S: Receita Federal 2023; Planalto Law 14.754/2023] It omits that tax makes frequent trading worse and that buy-and-hold defers tax.

### 4. Slow trend against day trade
**Replace the day-trade focus, but not because trend is proven.** [M: `classic.txt`] Four-coin trend_don returned +134.8/+6.8/−12.2% a year versus hold +104.7/−8.4/−16.8%, with falls −44/−35/−40% versus −86/−77/−65%. It lost money in C and failed the stated timing test there. It wins raw return, not necessarily return for the same average BTC exposure.

What the user feels: [M/exploratory replay] BTC-only version about **4–5 entries a year**; four-coin version **13–24 coin-trades a year**; **20–30 months underwater** in the worst stretch; worst fall **−35 to −44%**. Long flat stretches, exits before rebounds, years of waiting. That is still better than a 3% day-trade gamble, with no latency arms race or GPU.

### 5. Trained AI on top
The base has only **132 coin-trades; roughly 30–50 independent trend episodes and about three cycles.** BTC-only has ~30–40 entries total. That is not enough for a meta-label accept/reject model; require 500+ independent episodes.

Worth training: (i) **volatility/position size** on non-overlapping weekly dates across 30 coins—about 350 weekly cross-sections, effective independent time examples nearer 100–150, not 10,000 coin-rows; (ii) a **regime/exposure gate** on those weeks. LightGBM or ridge only. Not worth: direction-only hourly models, per-coin deep nets, stop/target tuning, joint direction+vol, pre-training on long history, or AI on 132 trades.

### 6. Vote
1. **30-coin crowded unwind** (agreed). Top 30 perps each month by prior-month quote volume, delisted included; F1: short if 24h OI change >80th percentile of 60d and funding >90th, long if funding <10th; hold 24h, no overlap. Cost 6 bps/side base, stress 12 bps +2 for small coins, real funding. Pass: ≥400 trades, ≥80 weeks, 7-day-block 95% LB>0, gross>24 bps, positive 2022 and 2023, survives stress. **3 looks** (24h confirm; 8h/48h descriptive).
2. **30-coin weekly ranking** (agreed). Long top 6/short bottom 6 by 28-day return skipping the last week, equal notional, 7-day hold, Monday 00 UTC. Cost 8 bps/side each leg plus funding. Pass: ≥80 weeks, 4-week-block LB>0, gross>2× cost, both years positive, survives dropping best 5 weeks. **1 look.**
3. **Repaired BTC slow trend.** Weekly 28-day momentum, spot long/cash, 11 bps/side, cash at CDI. Pass: 4-week-block LB>0 on net timing versus constant-weight BTC plus CDI. **1 look.** No sealed opening.
4. **None.**

**Sealed period:** keep closed now. If forced to name one, it is test 1, conditional on passing; not the 4-coin trend result.

**Probability a slow trend robot beats a fixed BTC sleeve with the same average exposure, after costs, in the sealed period: 30%.**
**Probability any day-trade robot beats zero there: 3%.**
