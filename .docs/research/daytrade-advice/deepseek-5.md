# Round 5 report

**1. Errors and recomputation.** I reopened only 2017–2023 files; no kept data. Recomputed: L30 exact funding, L40 weekend trend and L28 broad-market weekend (plus cost and outlier variants). No future-price leak found in L30 or L40, but both are fragile.

- **Spot/perpetual hedge (Astra):** 138 entries in 11 four-week blocks is not 138 independent bets: 131 arrived when over 40% of eligible contracts paid >10bp, so one common funding event drives most. 2022–23 had zero entries; the 0.92%/yr wallet gain is 94% from 2021. One contract reached 3.98× entry spot, so the claimed return ignores liquidation. Drop.
- **Funding carry (Opus A):** L30 exact recompute: **+53%/yr [+12,+95], no best 1% days +31%, 2019–21 +114 [52,179], 2022–23 +9 [−24,+42]**. Costs are flat 8bp for all perps, not 8/11; at 16bp it is +44 [+2,+87]. Top five coins are 55% of profit; the 1-day signal and >$50m variants both scored +65, so the 7-day rule was selected after variants. Confirm only.
- **Weekend trend (Opus B):** L40 recomputes **+27%/yr [+10,+44], timing +18 [+6,+31]**, but after 40 looks p≈0.19. Removing the best 1% of days leaves only +5% absolute against a ~+9% matched-holding benchmark: essentially all timing is in a few weekends. Static Fri/Sat without votes is +14 timing [−11,+38]. Worse, Opus’s own L28 shows liquid non-big-four market Fri–Sun earned **+104bp/weekend [38,176]** versus +7 for other two-day windows, so the votes/selection are not the source; the broad calendar effect is. No named payer. Confirm only.
- **Version 4 and control:** The control is the seventh look, on the same years. V4 minus control is +4% [−7,+15]; corrected timing +24 [−2,+53]. The BTC brake was already known in these years, and random picks with the same brakes averaged +26 in 2022–23 against +26. The model adds nothing. Drop V4; confirm the brake/control separately if at all.

**2. My own.** I withdraw **Rule A** as reported. It is the same pump-and-drain mechanism as the paused new-coin robot (`newcoins-scenarios.md`), not new. The reported +61% per trade is ~6× the existing replay’s +19% at 40-block delay (and +31% at 4-block), which is a defect signal.
- **Tax/sellable:** the code took the first snapshot with fields anywhere in the 16 days and never checked `available_at_ms <= creation+60s`; it can use future snapshots. It cannot support a 60s decision.
- **Fillability:** reserves are those the collector received; median collection delay is 14.4s plus execution. The 60s price is therefore not knowingly tradeable at 60s. The 75/90/120s tests move the grid, not delayed execution.
- **Creator/operator:** top 1% of creators produced 63% of tokens; one address had 1,631. Bets are clustered, and an operator can blacklist, raise tax, or drain on seeing a buy.
- **Sell failures:** the simulator pays every 300s exit from reserves, with one snapshot’s tax, no failed transaction, tax change, blacklist, MEV, or stale-reserve check. Many sellers would fail. Rule A stays dropped until a 60s-available, latency-aware, creator-clustered, failed-sell replay. Hourly range bursts stay a learner input only, untested as a robot.

**3. Combine.** One rule: **weekend trend + crash veto**. On the 30-coin non-big-four monthly list, invest only Friday 00:00–Sunday 00:00 using the 14/28/56-day vote weights as before, but set weight to zero for any coin that had a day >20% below the equal-weight market in the previous 7 days. This pairs the weekend effect with Opus’s only finding surviving 100 looks. Confirm once; do not assume it improves until tested.

**4. Vote** (probability beats its fair comparison over next 12 months after costs):
- **Funding carry:** confirm first; **35%** (comparison: cash).
- **Spot/perpetual hedge:** drop; **15%**.
- **Weekend trend:** confirm first (inside the combined rule); **30%** (matched-exposure holding).
- **BTC-trend brake/control on 30 coins:** confirm first; **40%**.
- **Version 4:** drop; **30%** vs its control.
- **Rule A:** drop; **10%**.
- **Hourly bursts:** drop as standalone, learner input only; **5%**.

**5. One confirmation** (up to three rules, each once on kept data):
1. **Funding carry** — same L30; pass if net >0, funding component > costs, positive without best 1% days, both halves positive, 95% block lower bound >0.
2. **Weekend trend + crash veto** — rule above; pass if timing 95% lower bound >0, positive without best 1% weekends and both halves positive, and weekend per-day return exceeds the other five days.
3. **BTC-trend brake/control** — equal-weight 30-coin list, version-3 vetoes/volatility cap, multiplied by BTC trend votes; pass if timing 95% lower bound >0, both halves positive, and worst fall ≤40%.
