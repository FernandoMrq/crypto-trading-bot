# Day-trade learner, second optimization round: result (2026-12-24)

Protocol written before running: `daytrade-round2.md`. Programs: `research/daytrade_round2.py`
and the saved outputs of `research/daytrade_experts.py`; tests:
`research/tests/test_daytrade_round2.py`. Development only on 2022-07-01 to 2023-12-31; the
sealed period 2024-01-01 to 2025-05-31 was not touched.

## Fee check: the 8/11 bps were total cost, not the Binance fee

- Binance USDⓈ-M Futures regular user (VIP 0): **maker 0.02% = 2 bps per side** and **taker
  0.05% = 5 bps per side**, charged on notional; **10% discount** when paid in BNB from the
  futures wallet (maker 1.8 bps, taker 4.5 bps). Funding is separate. Checked 2026-12-24 against
  Binance's USDⓈ-M fee page / futures fee FAQ and a dated October 2026 review of the FAQ.
- The earlier **8/11 bps per side** were 5 bps taker fee plus an assumed **3/6 bps of
  spread/slippage** by liquidity tier, not a fee Binance charges. The fee part was right; the
  total was a conservative assumption. Maker orders are cheaper only if they actually fill.

Re-scoring the six old variants at flat cost scenarios (net bps per trade; real funding kept):

| Variant | Pre-cost (gross+funding) | Breakeven/side | Taker 5 | BNB taker 4.5 | Base 6 (5+1 slip) | Maker 2 | Maker BNB 1.8 |
|---|---:|---:|---:|---:|---:|---:|---:|
| small_trees | +4.04 | 2.02 | -5.96 | -4.96 | -7.96 | +0.04 | +0.44 |
| shallow_trees | +0.16 | 0.08 | -9.84 | -8.84 | -11.84 | -3.84 | -3.44 |
| rank_objective | +7.91 | 3.95 | -2.09 | -1.09 | -4.09 | +3.91 | +4.31 |
| moe_regime | +6.23 | 3.12 | -3.77 | -2.77 | -5.77 | +2.23 | +2.63 |
| moe_tier | -0.30 | -0.15 | -10.30 | -9.30 | -12.30 | -4.30 | -3.90 |
| top_one | +8.76 | 4.38 | -1.24 | -0.24 | -3.24 | +4.76 | +5.16 |

Even the 5 bps taker fee alone, with zero spread or slippage, makes every old variant negative.
Maker fee 2 bps would leave positive means for four variants, but no maker fill is assumed and
the risk intervals still include zero: for example `rank_objective` pre-cost 99.5% interval is
[+0.50, +15.09] bps, so at 2 bps/side its lower bound is about -3.5 bps. No old variant passes.

## Four confidence-filter variants: all fail

Same frozen predictions, six quarters, 00/08/16 UTC slots, warmup 10 slots per quarter, causal
expanding spread quantile. Cost: **6 bps per side** (5 bps taker + 1 bp slippage) + real funding;
stress **11 bps per side** (5 bps fee + 6 bps slippage). Intervals 99.5% two-sided to correct for
all 10 looks on this development period. Maker-2-bps net is shown for information only.

| Variant | Trades | Gross | Funding | Net @6/side | 99.5% interval | 2022-H2 / 2023 | Trimmed | Stress 99.5% lo | Worst dd | Worst quarter | Control 97.5 | Maker 2 net | Pass |
|---|---:|---:|---:|---:|---|---:|---:|---:|---:|---|---:|---:|---|
| rank_quarter | 2,262 | +5.86 | +1.74 | -4.39 | [-23.63, +11.88] | -3.33 / -4.84 | -3.05 | -33.63 | -35.5% | 2023-01 -29.2 | -5.0 | +3.61 | fail |
| rank_half | 4,482 | +9.42 | +1.63 | -0.96 | [-11.85, +10.41] | +2.69 / -2.74 | -2.49 | -21.85 | -51.5% | 2023-01 -20.6 | -6.6 | +7.04 | fail |
| base_quarter | 3,042 | +5.75 | -1.69 | -7.94 | [-25.52, +8.71] | -5.51 / -8.95 | -4.20 | -35.52 | -38.3% | 2023-10 -29.4 | -4.1 | +0.06 | fail |
| base_top1_half | 1,688 | +15.97 | -1.03 | +2.94 | [-22.03, +26.76] | -12.28 / +10.18 | +8.13 | -32.03 | -43.2% | 2022-07 -14.2 | -2.1 | +10.94 | fail |

Weeks: 67, 75, 73, 78 respectively; all four pass the trade-count/weeks mark. `base_top1_half`
also passes positive mean, positive trimmed mean and the matched random control, but fails the
99.5% lower-bound mark, the two-halves mark, stress and drawdown. Control 97.5th percentiles are
-5.0, -6.6, -4.1 and -2.1 bps; three of the four beat their matched control, while `base_quarter`
(-7.94 bps) is below its control (-4.06 bps).

Quarterly net per trade (bps):

| Variant | 2022-07 | 2022-10 | 2023-01 | 2023-04 | 2023-07 | 2023-10 |
|---|---:|---:|---:|---:|---:|---:|
| rank_quarter | -19.3 | +14.1 | -29.2 | -11.8 | +9.2 | +31.8 |
| rank_half | -0.7 | +6.3 | -20.6 | -14.6 | +6.1 | +36.1 |
| base_quarter | -9.1 | -2.3 | +0.5 | +10.2 | -21.3 | -29.4 |
| base_top1_half | -14.2 | -10.3 | +32.4 | +8.2 | +3.8 | -2.1 |

## Reading

- **Fees were overstated only as total cost, not as Binance's fee.** The old 8/11 bps/side
  mixed the real 5 bps taker fee with 3/6 bps slippage. Still, at the fee-only 5 bps taker rate
  every old variant loses; `top_one` is -1.24 bps, `rank_objective` -2.09 bps. The strategy cannot
  be rescued by fee arithmetic alone; it needs maker fills or a larger gross edge.
- **`rank_objective` has the cleanest gross edge:** pre-cost +7.91 bps, 99.5% interval
  [+0.50, +15.09], and only -2.09 bps at pure taker fee. But its break-even all-in cost is 3.95
  bps/side; maker 2 bps/side would give +3.91 bps mean only if fills happen, and the lower bound
  after cost stays below zero.
- **The confidence filter found a pulse, not a pass.** `base_top1_half` (baseline model, trade
  only the top half of predicted max-min spread, 1 long + 1 short) raised gross to +15.97 bps and
  net to +2.94 bps at 6 bps/side, with trimmed +8.13 and control beaten, but only 78 weeks and
  1,688 trades; its 99.5% interval is [-22.03, +26.76], 2022-H2 is -12.28 bps, stress lower bound
  is -32.03 bps and worst drawdown is -43.2%. At maker 2 bps/side its mean would be +10.94 bps
  before fill/adverse-selection costs, still not statistically established.
- **All four fail the pre-registered mark.** No sealed period is opened and the day-trade robot
  stays off. The only remaining honest steps for this line are a conservative maker-fill/forward
  test of `base_top1_half` (or `rank_objective`), not more tuning on 2022-2023.

## Reproduce

```bash
cd research
uv run python daytrade_round2.py
uv run pytest tests/test_daytrade_round2.py tests/test_daytrade_experts.py \
  tests/test_daytrade_futures.py -q
uv run ruff check daytrade_round2.py tests/test_daytrade_round2.py
```

Saved artifacts: `.tmp/fut_intraday/round2/` (`results.json`, `results.md`, `fee-scenarios.md`,
trades and predictions).
