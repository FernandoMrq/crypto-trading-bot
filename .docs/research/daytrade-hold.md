# Day-trade learner: portfolio-aware execution test (2026-12-24)

Written before the formal portfolio simulation. Follows `daytrade-round2-results.md` and the
independent Astra 6.3 review. The review found that `trade_slots()` charges a full entry and exit
on every leg every 8 h even when the same contract and side remain selected; 43% of the
`rank_objective` legs repeat in adjacent slots.

Disclosure: a rough exploratory accounting check on 2026-12-24 removed the redundant exit+entry
charges from the saved trades (without quantity rebalancing). It suggested a small positive lift
but still failed stress and halves. That check is not a pass and has already been seen. This
formal test counts as **look 11** on the 2022-07-01 to 2023-12-31 development period; the sealed
period 2024-01-01 to 2025-05-31 stays closed. No new data is downloaded; only cached features,
predictions and execution columns are used.

## Frozen inputs and portfolio rule

- Predictions: saved `rank_objective-pred.npy` (6 predicted quarters, 00/08/16 UTC slots,
  top-3 longs + bottom-3 shorts predicted within the 30-coin universe).
- Capital: 1.0 (1 USDT unit of account) at 2022-07-01 00:00 UTC; gross target 100% of equity
  (0.5 long + 0.5 short), equal target notional = equity / 6 per leg, no extra leverage.
- At each slot start `h`, eligible coins are those allowed and with finite prediction. Top 3 by
  prediction are long targets, bottom 3 are short targets. For each target with a finite
  positive open price, desired signed quantity is `+/- equity / (6 * open)`.
- Trade only the difference between desired and current signed quantity at the slot open. One
  cost per side on the absolute traded notional (`|delta qty| * open * cost_per_side`): base
  **6 bps/side** (5 bps taker fee + 1 bp assumed slippage/spread), stress **11 bps/side**
  (5 bps fee + 6 bps assumed slippage/spread). Real funding is applied each slot from the
  dataset. No maker fill is assumed.
- Hold through the 8 h block: price P&L = qty x (exit open - entry open); funding =
  -qty x entry price x slot funding rate. If an exit open is missing, force-close that leg at
  last close x (1 - side x 1%), pay the exit cost, and do not carry it into the next slot.
  If fewer than 6 eligible predictions exist, keep current quantities unchanged for that slot.
- At the end of the last slot, liquidate remaining quantities at the last exit price and pay
  the exit cost. Equity evolves by price P&L + funding - all costs; no margin call/liquidation
  beyond the 100% gross model.
- This tests execution/turnover accounting, not maker fill probability. It does not prove the
  signal or fills for live trading.

## Metrics and pass mark

Report: executed leg orders (nonzero delta legs), slot count, weeks, fees, turnover, gross and
funding bps, mean net bps per slot, geometric mean, compounded return, drawdown, quarterly and
half-period results, trimmed mean, stress mean and lower bound, and control. Weekly-block
bootstrap uses whole UTC weeks, 10,000 draws, seed 7. Because this is look 11, intervals are
**99.55% two-sided** (tails 0.05 / 22 = 0.2273%).

All required to pass:
1. at least 1,500 executed leg orders and at least 60 traded weeks;
2. mean net per slot above zero and its 99.55% weekly-block lower bound above zero;
3. 2022-H2 and 2023 both positive on compounded return and mean net per slot;
4. trimmed mean above zero after removing the best and worst 1% of slot returns;
5. 99.55% lower bound above zero under stress 11 bps/side;
6. mean net above the 97.5th percentile of a matched random control (1,000 draws): keep the
   same six model-selected symbols and schedule, randomly assign 3 of them long and 3 short in
   each slot, and run the identical portfolio-aware delta simulation with the same costs/funding;
7. worst peak-to-trough drawdown of the equity curve above -40%;
8. compounded development return above zero.

If any mark fails: day-trade line retires, sealed period remains closed, no more tuning on
2022-2023. If all pass: freeze this document and code, open the sealed period once, and a pass
goes to forward paper, never real money directly.
