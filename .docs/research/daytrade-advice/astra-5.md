# Astra · Round 5

## 1. Errors

**Rule A made zero eligible trades.** My exploratory replay of the local BNB tables, 29 November–14 December 2026, found 8,181 pools meeting the flow test and 7,736 also meeting the trace's undocumented 2 BNB reserve minimum. None had a usable snapshot by creation +60 seconds. Among the 7,360 accepted retrospectively, the earliest qualifying reading arrived at 60.513 seconds, median 6.01 hours. `config/rpc.toml` schedules the first check at one minute. Waiting for the result changes the strategy.

`deepseek-4.err:3708–3734` drops snapshot receipt times and mixes reserves in wei with an order in BNB. It effectively removes price impact. My replay reproduced +60.87%. A 0.5 BNB clip equals a median 5.24% of quote reserves and exceeds the configured spend limit fiftyfold.

| Retrospective diagnostic | Mean per attempt | Remove best 1% |
|---|---:|---:|
| Original units | +60.9% | +55.5% |
| Correct units and tax before sale | +43.8% | +39.6% |
| Chain reserves at 78/318 seconds | +28.6% | +25.3% |
| Also enforce execution checks | +19.6% | +18.0% |

All four retain future tax knowledge. Signal inputs used receipt times. For execution I approximated the existing 40-block delay by 18 seconds, versus measured median data lag of 14.4 seconds. Using 15% slippage limits, 2,001 buys failed. Of 5,359 remaining attempts, 1,163 exits had under 0.1 BNB, four more lacked three outside sales and 12 more breached slippage. I charged gas and wrote failed exits to zero. These are proxies. Logs cannot establish wallet-specific reverts, transaction ordering or operator reaction.

**2,136 creator addresses give no independent bet count.** One bytecode hash covers 7,112 trades. The other 248 averaged **−6.7%**, trimmed −17.2%, under the last diagnostic. Shared code needn't mean shared ownership. An earlier drain or selective blacklist could erase the gain. This repeats the paused robot's scripted launches with simpler flow thresholds and a fixed exit. The reported halves actually split six/ten days (`20791` cutoff). Equal halves gave +69.0/+55.8% before correction.

**Ten looks** in `explore-astra/*5.py` — flow/liquidity, original replication, corrected units, snapshot cutoff, delayed reserves, failure checks, creator/template concentration, excluding dominant template, clip fraction, equal halves.

**Opus.** `l4.py` and `l7.py` charge target differences, omitting weight drift. `b.py` fills gaps using copied opens and assumes last close less 1% after disappearance. Neither guarantees execution. Funding portfolios use twice wallet exposure without liquidation checks. Recent +9% [−24,+42] is weak. Weekend trend came last among roughly 100 comparisons and lost relative to holding in 2022.

**V4.** `v4-control.py` replaces seven overlapping entry cohorts with immediate daily positions, so vetoes also force faster exits. The comparison changes more than selection. Both reuse BTC trend discovery years and optimistic delisting fills. Model advantage +4 [−7,+15] points/year (`robots-results.md`) remains unresolved.

## 2. My withdrawal

Drop my hedge. Funding explained almost everything, 2021 supplied 94% of profit and 2022–23 produced one trade. It does not justify a confirmation slot.

## 3. Combine

Keep only the existing control. At each UTC close use tomorrow's protocol top 30. Zero any coin with absolute daily return relative to the list above 20 percentage points in seven days. Otherwise weight each at min(1, 4% / 30-day daily volatility) / 30. Scale down to 2% daily basket volatility using 30 closes, then multiply by BTC's positive 14/28/56-day vote fraction. Rebalance next open.

## 4. Votes

Subjective probabilities of beating the named alternative net over twelve months. No paper build yet.

| Candidate | Vote | Comparison | Chance |
|---|---|---|---:|
| Funding carry | Confirm | Cash | 54% |
| My hedge | Drop | Cash | 15% |
| Weekend trend | Confirm | Exposure-matched list | 43% |
| BTC brake control | Confirm | Same brake on BTC alone | 40% |
| V4 | Drop | Control | 34% |
| Rule A as written | Drop | Cash | 0% |
| Range bursts | Drop | Cash | 20% |

## 5. One confirmation

Freeze all three before opening September 2025–October 2026 once. Use 20,000 joint four-week block draws. Require the 1.67th percentile of paired net excess above zero for each. Charge drift-adjusted turnover, reject unresolved exits.

- **Control** at 16 bp/side versus BTC alone at 11 with identical vote gate and volatility caps. Require drawdown below 40%.
- **Weekend** at 16 bp/side against the same list held continuously at the strategy's mean exposure, recomputed each draw. Also beat the same votes on the other five days per invested day.
- **Carry** at 8 bp/side with actual funding, no liquidations, funding above costs and positive net after removing best 1% of days.

No kept or sealed rows opened.
