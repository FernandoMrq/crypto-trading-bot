# Day-trade learner, portfolio-aware execution test: result (2026-12-24)

Protocol written before running: `daytrade-hold.md` (look 11). Program:
`research/daytrade_hold.py`; tests: `research/tests/test_daytrade_hold.py`. Development only on
2022-07-01 to 2023-12-31; the sealed period 2024-01-01 to 2025-05-31 was not touched and no new
data was downloaded. Frozen `rank_objective` predictions from `.tmp/fut_intraday/experts/`.

## Result: fails all required marks

The simulator now holds positions across 8 h slots and trades only the signed quantity difference
against the equity/6 per-leg target, paying 6 bps/side on traded notional at slot open, real
funding each slot, forced exits when an exit open is missing (6), and final liquidation. Stress
cost is 11 bps/side. Weekly-block bootstrap uses 10,000 draws, seed 7, 99.55% two-sided intervals
(tails 0.05 / 22).

| Metric | Base 6 bps/side | Stress 11 bps/side |
|---|---:|---:|
| Executed delta leg orders | 15,448 | 15,448 |
| Slots / weeks (traded) | 1,646 / 79 (79) | 1,646 / 79 (79) |
| Gross bps/slot | +6.49 | +6.49 |
| Funding bps/slot | +1.42 | +1.42 |
| Fees bps/slot | 6.89 | 12.64 |
| Net bps/slot | **+1.02** | **-4.73** |
| 99.55% interval bps | [-6.55, +8.41] | [-12.35, +2.77] |
| Geometric mean bps/slot | +0.49 | -5.26 |
| Compounded return | +8.41% | -57.91% |
| Worst drawdown | -49.19% | -70.27% |
| Trimmed mean bps/slot | +1.16 | -4.59 |
| Forced exits | 6 | 6 |
| Mean turnover (x equity/slot) | 1.147 | 1.147 |

Halves:

| Period | Slots | Net bps/slot | Compounded |
|---|---:|---:|---:|
| 2022-H2 | 552 | +4.06 | +21.57% |
| 2023 | 1,094 | -0.51 | -10.82% |

Quarters:

| Quarter | Slots | Gross bps | Funding bps | Fee bps | Net bps | Compounded |
|---|---:|---:|---:|---:|---:|---:|
| 2022-07 | 276 | +4.26 | -0.35 | +7.20 | -3.29 | -10.29% |
| 2022-10 | 276 | +18.02 | +0.54 | +7.15 | +11.41 | +35.52% |
| 2023-01 | 270 | -6.54 | +0.44 | +7.20 | -13.30 | -31.29% |
| 2023-04 | 273 | +3.22 | +1.06 | +6.78 | -2.51 | -7.52% |
| 2023-07 | 276 | +5.70 | +3.73 | +6.50 | +2.94 | +7.17% |
| 2023-10 | 275 | +13.97 | +3.09 | +6.51 | +10.55 | +30.95% |

Matched random control (same six selected symbols and schedule, random 3 long / 3 short per
slot, 1,000 draws): mean -9.43 bps/slot, 97.5th percentile -5.18 bps, max -1.73 bps, min -16.89
bps. The model beats the control.

Pass marks:

| Mark | Result |
|---|---|
| Orders >= 1,500 and traded weeks >= 60 | PASS (15,448; 79) |
| Mean net > 0 | PASS (+1.02 bps/slot) |
| 99.55% weekly-block lower bound > 0 | **fail** ([-6.55, +8.41] bps) |
| 2022-H2 and 2023 positive (mean and compounded) | **fail** (2023 mean -0.51 bps, -10.82%) |
| Trimmed mean > 0 | PASS (+1.16 bps/slot) |
| Stress 99.55% lower bound > 0 | **fail** ([-12.35, +2.77] bps) |
| Mean net > matched random control 97.5th percentile | PASS (+1.02 > -5.18 bps) |
| Worst drawdown > -40% | **fail** (-49.19%) |
| Compounded development return > 0 | PASS (+8.41%) |

Overall: **fail** (4 required marks fail).

## Reading

- **Delta rebalancing helped, as the arithmetic predicted, but not enough.** Holding positions
  instead of closing and reopening every 8 h cut average fee cost from about 12 bps per full
  leg trade to 6.89 bps per slot (mean turnover 1.147x equity per slot) and lifted
  `rank_objective` from the old -4.09 bps/trade at 6 bps/side to +1.02 bps/slot. Gross + funding
  stayed +7.91 bps/slot (+6.49 + +1.42), matching the known pre-cost edge. This is close to the
  rough exploratory hold diagnostic (+1.07 bps/trade), not a new source of alpha.
- **The edge still sits inside the noise and below costs.** The 99.55% interval is [-6.55,
  +8.41] bps; geometric mean is only +0.49 bps; 2023 loses (-0.51 bps/slot, -10.82%) and the
  worst quarter is 2023-01 (-13.30 bps/slot). At the stress cost of 11 bps/side the line loses
  -4.73 bps/slot and -57.91% compounded. Worst drawdown -49.19% exceeds the -40% limit.
- **Break-even remains below the taker cost.** The gross + funding edge of +7.91 bps/slot needs
  total costs under roughly 3.95 bps/side; even 6 bps/side with reduced turnover is too high,
  and maker fills are not assumed.
- **Protocol decision:** because the pre-registered test failed, the day-trade line retires, no
  more tuning is done on 2022-2023, and the sealed period 2024-01 to 2025-05 remains closed. No
  order-book recorder or bulk data collection is started from this failed branch. The daily BTC
  trend paper robot remains the only robot in test; day trade stays off.

## Reproduce

```bash
cd research
uv run python daytrade_hold.py
uv run pytest tests/test_daytrade_hold.py -q
uv run ruff check daytrade_hold.py tests/test_daytrade_hold.py
```

Saved artifacts: `.tmp/fut_intraday/hold/` (`results.json`, `results.md`, `slots.npy`,
`orders.npy`, `stress-slots.npy`, `control.npy`; ignored by git).
