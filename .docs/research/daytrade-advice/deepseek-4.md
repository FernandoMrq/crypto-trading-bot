# Round 4 report — DeepSeek Flash

No kept rows were opened: 2024-01 to 2025-05 was untouched; 1-second files after 2026-08 and new-coin files after 2026-12-14 were not read. A directory listing showed later folder names, no data.

## 1. What the data shows

- **Launch is industrial and mostly lifeless.** 166,464 new pairs in 16 days; only 24,311 (14.6%) got liquidity and swaps. 18,205 creators produced 142,266 snapshot tokens; the top 1% of creators launched 63% of them (top address alone: 1,631 tokens).
- **Traded pools die fast and drain almost completely.** Median last trade was 14.7 minutes after creation; 50.4% stopped before 15 minutes, 77.0% before one hour, only 12.0% traded past 24 hours. Peak-to-final quote reserve fell >90% in 95.9% of active pairs.
- **LP burning is neither common nor protective.** 87.6% of active pools had 0% LP burned; only 7.0% had ≥90% burned. The LP≥90% strategy returned +5.0% [-4.0, +14.5] on 407 trades, far below the unburned majority.
- **Early buy pressure separates the next five minutes.** First-minute buys/unique buyers/buy volume predicted continuation: 7,360 selected pairs had only 407 (5.5%) stop trading before the 300 s exit, and the median reserve ratio kept rising through 480 s before collapsing by 600 s.
- **1-second data shows a narrow U.S.-hours volatility peak, not a cheap edge.** 13:00–15:00 UTC had the highest hourly absolute returns in all four coins (BTC 43.8 bp at 15:00; ETH 55.6 at 13:00; SOL 62.5 at 14:00; XRP 59.4 at 14:00). Hourly range bursts >3× the prior 48-hour median preceded next-4-hour returns of +14.9/+14.1/+27.6/+37.3 bp for BTC/ETH/SOL/XRP (n=108/125/67/70), versus baselines +0.5/+3.2/+3.4/-0.5 bp; after 22 bp spot round-trip cost this is approximately zero.

## 2. Candidate

### Rule A — first-minute launch continuation

- **Universe:** every WBNB-quoted pair created on each allowed day.
- **Signal, measured only from the first 60 seconds after pair creation:** at least 5 buy swaps, at least 3 distinct buy recipients, at least 1 BNB of quote bought, buy quote volume > sell quote volume, and at least 1 sell swap.
- **Filter:** simulated sellable = yes, buy and sell tax ≤5% (almost all measured 0/0).
- **Trade:** buy 0.5 BNB at 60 s, sell at 300 s; one trade per pair; PancakeSwap-style CPMM price impact, 0.25% pool fee each side, measured transfer tax, 0.0005 BNB gas each leg.
- **Result, 2026 only:** 7,360 trades over 16 days; mean +60.9%, median +86.0%, day-block bootstrap 95% CI [+48.4%, +70.8%]; win rate 76.8%; removing the best 1% of trades still +55.5%. Two 8-day halves: +72.4% and +57.1%. Total +2,240 BNB on 0.5 BNB clips; peak concurrent positions 8 (4 BNB), average 1.28 (0.64 BNB). No other year exists in this sample.
- **Who pays / why it might continue:** later buyers during the launch pump; selected pools kept receiving net quote inflow for minutes. Launch operators and copycat bots need exit liquidity. It persists only while launch pumps outrun snipers; latency, MEV, failed transactions or a new exit schedule would kill it. Entry delay is tolerated but decayed: 75 s +47.5%, 90 s +37.8%, 120 s +22.9%. Exit 600 s collapsed to median -33.5%.
- **Confirmation test (one look, kept data ≥2026-12-15):** same rule, same costs, all WBNB pairs. Pass: ≥500 trades, ≥5 distinct days, day-block 95% lower bound >0, both halves positive, best-1%-trimmed mean >0, and no creator supplying >10% of trades. Otherwise reject.

No second or third new strategy survived costs and robustness.

## 3. Useful signals

- **For the learning robot:** daily counts and magnitudes of hourly range bursts (>3× prior 48 h median) are the only 1-second-derived input worth adding. Measured as a next-4-hour event study across four coins: positive gross returns in all four (+14 to +37 bp), though direct spot trading breaks even after costs. Whether they add to a 7-day, 30-coin model is untested.
- **For a new-coin robot:** first-60-second unique buyers and net buy quote are useful selection features, but they are already the core of Rule A, not a separate signal.

## 4. Dead ends

- Hourly taker imbalance → next 1 h/4 h: correlations -0.012 to +0.037; after 11 bp spot cost, long-only returns were -4 to -18 bp (one ETH exception).
- Hourly range-burst direct trade: +14 to +37 bp next 4 h gross, approximately zero net of the 22 bp spot round trip.
- Hour-of-day trade (13:00–15:00 UTC): gross +6 to +12 bp, below 22 bp cost.
- Weekend effect: median hourly quote volume 10–33% lower; returns essentially zero.
- LP≥90% filter: +5.0% [-4.0, +14.5], 407 trades.
- Exit at 600 s: median -33.5%, best-1% trimmed +14.5%; not tradable.
- Unfiltered “all active at t=0, exit 300 s”: dominated by microscopic-pool outliers and discarded.

## 5. Looks

**40 looks total:** 1 pairs census; 2 snapshot census; 3 sample-pair timeline; 4 six-pair timeline check; 5 active-pool lifetime/drawdown table; 6 first-60-second flow distribution; 7 active tax/sellable/LP table; 8 creator concentration; 9 hourly 1s OHLCV; 10 hour-of-day; 11 weekend/weekday; 12 hourly taker imbalance (1 h/4 h); 13 hourly range burst (1 h/4 h); 14 daily taker imbalance; 15 Rule A (entry 60, exit 300); 16 entry 75; 17 entry 90; 18 entry 120; 19 exit 120; 20 exit 180; 21 exit 240; 22 exit 330; 23 exit 360; 24 exit 420; 25 exit 480; 26 exit 600; 27 exit 900; 28 exit 1800; 29 size 0.05 BNB; 30 size 0.1; 31 size 0.25; 32 size 1.0; 33 low thresholds; 34 high thresholds; 35 no-sell requirement; 36 exclude top 3 creators; 37 LP≥90%; 38 all active entry 0 exit 300; 39 high/exit 600; 40 high/exit 1800.
