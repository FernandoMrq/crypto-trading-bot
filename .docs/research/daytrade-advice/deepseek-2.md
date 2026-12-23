# Round 2 — DeepSeek Flash
**M** measured, **S** sourced, **C** calculated, **O** opinion.

## 1. Attack
**Astra.** Weakest: spot long-only at 90 minutes leaves only one side and one cost lever—being right by >22 bps. The screen then showed H1 gross +2.4 against net −19.5 (M: `screen.txt`), so her own rule is dead. Her Jan–Jun 2027 test with 1,100 trades also takes months and ignores 2022–23.

**Opus.** Weakest: he would open the sealed 2024-01–2025-05 period after 317 trades on four coins, CI [−55.7,+132.6] (M: `fut-screen.txt`). That burns the only clean period on an underpowered 24h result. Repeat on 30 coins first.

**DeepSeek.** My round-1 rebound, compression, lead-lag and calendar ideas all failed; none had a funding or cross-sectional mechanism. My “300 trades, +5 bps” stop was too loose and ignored multiple looks. Changed mind: abandon 1–60m price prediction; the only positive was 24h OI/funding; maker entries save little fee.

**Code/rules.** (i) Futures funding is off by one: `paid[i+h]-paid[i]` excludes the entry stamp and zero-fills missing funding (M: `fut_screen.py`), so 24h F1 can miss a settlement. (ii) H1 and H1x enter at different times—H1 waits an extra minute—so the screen cannot isolate confirmation (M: `screen.py`). (iii) The model’s 2/98 cuts are fitted on training predictions with no validation year; 16 looks have no multiplicity correction. It caused no false pass here, but it would. (iv) H5 holds seven days and is bootstrapped by single days—wrong block length. (v) Spot VIP0 maker and taker are both 10 bps before discount (S: Binance fee schedule), so maker entry saves spread, not the fee.

## 2. Strategies still worth a test
1. **30-coin crowded unwind, 24h**—rule in §4. Payer: levered longs/shorts forced out. Data: 5m perp, funding, OI, 2022–23. Four coins: 24h gross +33.0, net +32.8, 317 trades; 8h +9.4/+3.9, 490 (M). Thirty coins should give roughly 2k–3k (C). Kill: week-block net LB ≤0, gross <2× tiered cost, or the funding fix removes it. Not day trade at 24h.
2. **Delta-neutral funding/basis carry**—short perp plus long spot when three-settlement funding is >90th percentile of 90d and >20% annualized; exit below median for two settlements; BTC/ETH. Payer: levered longs. Data: aligned spot+perp 5m and funding, needing a new development download; current sets do not overlap. Gross 30–100 bps/episode against 34 bps round-trip both legs (O/C); only >30% annualized clears. Maybe 20–40 episodes in two years (O). Kill <30 independent episodes or net LB ≤0. Not day trade.
3. **Cross-sectional funding carry**—weekly rank 30 perps by trailing three-settlement funding; long bottom quintile, short top, equal notional, beta-hedge with BTC; hold 7d. Payer: levered longs paying funding. Data: funding, OI, 5m, 30 coins, 2022–23. Funding spread 50–150 bps/week before price risk (O) against 48 bps pair round-trip plus hedge. About 600 pair-weeks (C). Kill net LB ≤0 or gross <2× cost. Not day trade.
4. **Maker entry after forced selling, 30–90m**—H1 signal, bid at signal close, fill only if traded through in 1–3m, exit 90m; BTC/ETH futures. Payer: urgent sellers. Data: live book only; no free history. Saves 1–3 bps spread plus 3 bps futures maker fee, but H1 gross +2.4 means adverse selection must be negative to clear ~22 bps. 1,751 signals in 17 months; fills unknown. Kill fill rate <20%, or filled gross worse than taker by more than saved. This is the only day-trade candidate.
5. **New-perp listing funding fade**—first 24h of a new USD-M perp, short when funding >50% annualized and OI rising, hold 8–24h. Payer: listing attention and levered longs. Data: listing dates, 5m, funding, OI. Expected 50–200 bps against 12–20 cost (O), but only ~20–50 events (O). Kill <50 independent listings or net LB ≤0. Event trade, not intraday.

Calendar/volatility as standalone entries: no—H4 gross −19.5 over 202 (M). Volatility belongs in sizing.

## 3. What to train together
Ordered by value for effort; train side by side, not under one joint loss.

1. **Volatility/range quantiles.** Input: 5m/1h returns, realized vol, volume, funding, OI change. Target: log future range or |return| over 4/8/24h. Rows: 840k 5m for four coins over two years; 6.3M for 30. Check quantile loss out of sample against EWMA and net effect on stops/size. Simplest: EWMA, then three-quantile LightGBM. High value, cheap, cannot create edge.
2. **Meta-label accept/reject.** Input: rule score, vol, funding, spread proxy, hour. Target: net PnL >0 or triple-barrier hit. Rows: only rule trades—317 now, ~2k at 30 coins; too few for trees. Check accepted-trade net against all trades on a held-out year, keeping >300 accepted. Simplest: logistic with 3–5 features. Only after a rule has gross > cost.
3. **Pooled cross-sectional rank/carry model.** Input: coin momentum, funding, OI, vol, volume share. Target: next-week return demeaned by date. Rows: 30×750 daily = 22.5k, weekly 4.7k. Check rank IC by week and net long-short after cost. Simplest: ridge or five-feature LightGBM with date normalization. Train together across coins, not across targets. This is the ranking model worth building.
4. **Market-state gate.** Input: BTC trend/vol, breadth, aggregate funding, dispersion. Target: next-week dispersion/regime, not strategy PnL. Check the gate improves held-out net with ≥400 trades. Simplest: two-state threshold. Low priority, high overfit risk.
5. **Slippage/fill model.** Needs recorded book: spread, depth, queue, vol; target signed slippage/fill. No rows now; use an empirical table once recorded. Essential for maker, impossible today.

Drop: a bigger direction-only model (rank IC −0.04 to +0.03; M), direct PnL sizing (overfits), pre-training on long history (only helps sequence book models; no book or GPU), multi-task direction+vol (separate heads first; trees cannot share), and sharing weights with the new-coin robot (different listing base rate and horizon; share code and costs only).

## 4. 30-coin repeat
Yes, but only survivorship-free. Universe: each month, point-in-time top 30 USD-M perps by prior-month quote volume, including coins later delisted; if a coin disappears, exit at its last open and charge cost. If delisted data cannot be obtained, do not run—it is survivors-only. Signal F1, 24h primary; 8h/48h descriptive. Costs: 5 bps fee + 3 bps slippage per side base, stress 12; add 2 bps below $10m daily volume. Charge funding at entry and exit. Resample seven-day weeks across all coins, not trades. Pass: ≥400 trades, ≥80 weeks, net >0, week-block 95% LB >0, gross >2× base round-trip (32 bps) and above same-period drift, positive in both 2022 and 2023, survives stress. Looks: one confirmatory at 24h; two descriptive only. One sealed opening if it passes.

## 5. Vote
1. **30-coin crowded repeat**, 2022–23, one day CPU. It settles the only positive prior.
2. **Cross-sectional funding carry**, same panel, weekly, one day CPU. It tests the non-price-prediction channel and gives the ranking model its first real target.

Stop looking for a day-trade edge if experiment 1’s 8h secondary is ≤0 and experiment 2 fails: no cheap day-trade mechanism remains, and the maker path needs months of recorded book before it can be tested honestly. A passing 24h result is a multi-day robot, not day trade.

**Probability that any of this ends in a day-trade robot that beats costs in the sealed period: 5%.**
