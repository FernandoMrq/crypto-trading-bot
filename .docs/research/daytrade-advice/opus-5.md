# Review of all findings: Opus 5.6, fifth answer

**The brake is real in these years, but the 30 coins add nothing to it: BTC alone with the same brake did at least as well.** Kept and sealed data not opened. Data to 2023; new coins on three allowed days. Intervals are 95%. "Timing" = yearly return beyond holding the same average amount.

## 1. Errors

**BTC-trend brake, version 4 and its control.** I found no future data in the trading code, and costs and dead coins are handled.

| Rule | 2019-21 a year / worst fall | 2022-23 a year / worst fall | Timing |
|---|---|---|---|
| Control: 30 coins, brakes, no model | +63% / -35% | +14% / -30% | +20 [+4, +36] |
| Same, without BTC votes | +63% / -44% | -15% / -59% | +4 [-8, +16] |
| 30 coins, votes only | +84% / -45% | +12% / -41% | +23 [+3, +44] |
| **BTC only, votes** | +148% / -39% | +25% / -36% | +30 [+9, +51] |
| **BTC only, votes and volatility cap** | +92% / -24% | +22% / -29% | +24 [+6, +42] |

- **More than BTC trend? No.** At equal volatility the control earned 12% a year less than the last row [-39, +12].
- **Is the brake luck?** Shifting the votes in time never matched it in 60 tries. Other lookbacks (7-14-28 and 28-56-112) still give +14, but those intervals touch zero.
- **Remaining flaw:** we chose BTC trend after seeing these years. Version 2's signals (mine) were also found on them, so versions 2 to 4 are not clean tests.

**Astra's spot/perpetual hedge: arithmetic confirmed, too small.** My separate rebuild gives 136 trades and +38.7 bps per slot (Astra: 138 and +39.9).

- The whole wallet earns **0.88% a year**.
- February 2021 alone supplies 59% of it.
- 2022 and 2023 gave one trade. The confirmation asks for 100, so it would probably end undecided.

**DeepSeek's Rule A: not tradable as written.**

- **Future information.** On three sampled days, I took pairs with 6+ swaps in their first minute. **None** had a snapshot showing "sellable" and both taxes by 60 seconds; 15% of those that ever got one had it by 120 seconds. The median wait was about 6 hours.
- **Delay.** Our measured data delay is 14.4 s (`daily-walkforward.md`). DeepSeek's own table drops from +61% to +48% at 75 s and +23% at 120 s. Stored arrival times are assumed: event time + 999 ms (`bsc_pairs.rs:278`).
- **Nothing new.** It is the paused robot's pump and drain: 1,438 of its 1,456 purchases lost over 80% of their liquidity within an hour, and 979 opened with the same 6.17 BNB.
- **Independent bets:** 7,360 trades are closer to a few operators over 16 days. An operator can drain earlier or block our sale; a replay cannot show either.

## 2. My own

- **Weekend trend: withdrawn.** I had no explanation for who pays, and DeepSeek found weekend returns near zero in June to August 2026.
- **Funding carry: weaker.** Astra shows rich funding nearly vanished after 2021. Mine made only +9% [-24, +42] in 2022-23 at twice the wallet. Confirm, do not build.
- **Vetoes:** a true pattern, but I have not shown that they help a robot.

## 3. Combine: one robot

**"BTC tendência"**: the BTC votes plus the volatility cap.

- Every day at 00:00 UTC, count how many of BTC's 14, 28 and 56-day returns are positive.
- BTC share = votes / 3 x min(1, 2% / BTC's 30-day daily volatility). The rest stays in USDT.
- Trade at the next open, spot, 11 bps per side. No model, no other coin, no debt.

It is simpler than version 4 and fell less. It is **not** day trade and **not** proven.

## 4. Vote

| Candidate | Vote | Fair comparison | Chance |
|---|---|---|---|
| BTC votes + cap (section 3) | **Paper now**, and confirm | Same average BTC held | 55% |
| Brake on the 30-coin list | Drop: BTC alone is simpler | Same share of the list | 52% |
| Version 4 | Drop | Its control | 45% |
| Funding carry | Confirm first | Zero | 45% |
| Spot/perpetual hedge | Drop | A safe dollar yield | 10% |
| Weekend trend | Drop | Same average amount | 40% |
| DeepSeek's Rule A | Drop as written | Zero, with real fills | 10% |

DeepSeek's range-burst signal: drop; its gain is about its cost.

## 5. The one confirmation

1. **BTC votes + cap**, 2025-09 to 2026-10. Pass: timing above zero and worst fall under 30%. This is not clean: we already saw a 28-day BTC rule on those months. One year can reject it, not prove it.
2. **Funding carry**, rule in `opus-4.md`, 2025-06 to 2026-10. Pass: net above zero, funding received above trading costs, and positive without the best 1% of days.

**Leave the third place empty.** Rule A must first be rebuilt using only what was known at purchase time.

The only clean test left for BTC trend is **forward, on paper, from today**.

## Looks: 10

Hedge rebuild; control; without votes; votes only; BTC votes; BTC votes with cap; control against BTC; shifted votes; two other lookbacks (one look); snapshot timing.
