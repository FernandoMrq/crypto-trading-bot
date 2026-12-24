# Day-trade learner, optimization round: result (2026-12-23)

Fee note (2026-12-24): the 8/11 bps per side used here were 5 bps Binance taker fee plus 3/6 bps
assumed slippage, not the Binance fee alone. Fee check and a new confidence-filter round are in
`daytrade-round2-results.md`.

Protocol written before running: `daytrade-experts.md`. Program: `research/daytrade_experts.py`;
tests: `research/tests/test_daytrade_experts.py` and `research/tests/test_daytrade_futures.py`.
Development on the same 2022-07-01 to 2023-12-31 walk-forward as the first learner. Six variants,
one look each; intervals corrected for six tries (99.17% two-sided = tails 0.4167%).

## Result: all six fail, day-trade robot stays off, sealed period stays closed

1,646 decision slots at 00/08/16 UTC, 79 weeks, 101 different contracts (30 per month), 60 features,
8-hour hold, 8/11 bps per side by monthly volume rank plus real funding. Every 3+3 variant traded
all 9,876 slot legs; `top_one` traded 3,292 (1,646 x 2 legs). Forced exits: 5 to 15 per variant.
`top_one` predictions are byte-identical to the original failed baseline (max difference 0.0).

| Variant | Trades | Gross bps | Funding bps | Cost/side bps | Net bps | 97.5% interval | 99.17% interval | 2022-H2 / 2023 net | Trimmed | Stress 99.17% lo | Rank corr | Worst dd | Worst quarter | Control 97.5 | Pass |
|---|---:|---:|---:|---:|---:|---|---|---:|---:|---:|---:|---:|---|---:|---|
| small_trees | 9,876 | +5.74 | -1.70 | 9.46 | -14.87 | [-20.18, -9.76] | [-22.18, -8.03] | -14.48 / -15.06 | -13.37 | -33.25 | +0.032 | -92.2% | 2022-10 -17.1 | -15.2 | fail |
| shallow_trees | 9,876 | +1.77 | -1.61 | 9.51 | -18.86 | [-24.28, -13.47] | [-26.23, -11.38] | -22.45 / -17.05 | -17.78 | -37.16 | +0.023 | -96.2% | 2022-07 -23.0 | -15.2 | fail |
| rank_objective | 9,876 | +6.49 | +1.42 | 9.44 | -10.97 | [-16.21, -5.88] | [-17.97, -4.05] | -7.71 / -12.62 | -12.50 | -29.05 | -0.003 | -87.9% | 2023-01 -24.9 | -15.2 | fail |
| moe_regime | 9,876 | +7.24 | -1.01 | 9.51 | -12.78 | [-17.94, -7.80] | [-19.78, -6.21] | -10.39 / -13.99 | -11.09 | -30.75 | +0.031 | -89.1% | 2022-07 -19.2 | -15.2 | fail |
| moe_tier | 9,876 | +0.74 | -1.04 | 9.55 | -19.41 | [-25.03, -13.77] | [-26.73, -11.78] | -8.94 / -24.69 | -16.44 | -37.64 | +0.021 | -96.4% | 2023-10 -33.0 | -15.2 | fail |
| top_one | 3,292 | +9.61 | -0.85 | 9.44 | -10.13 | [-20.09, -0.48] | [-23.58, +2.55] | -9.81 / -10.29 | -6.75 | -34.69 | +0.027 | -89.7% | 2022-10 -13.1 | -12.2 | fail |

Cost/side is the mean implied by `(gross + funding - net) / 2`; round-trip cost is about 18.9-19.1
bps. Control is the 97.5th percentile of the matched random control (3+3 for the 3+3 variants,
1+1 for `top_one`; control means -19.13 and -18.95 bps). Net, intervals, halves, trimmed, stress,
drawdown and pass mark are in bps per trade except drawdown. Only trade count (all variants) and
beating the random control (small_trees, rank_objective, moe_regime, top_one) pass; every other
mark fails for every variant.

### Quarterly net per trade (bps)

| Variant | 2022-07 | 2022-10 | 2023-01 | 2023-04 | 2023-07 | 2023-10 |
|---|---:|---:|---:|---:|---:|---:|
| small_trees | -11.9 | -17.1 | -16.5 | -12.6 | -16.7 | -14.4 |
| shallow_trees | -23.0 | -21.9 | -18.3 | -8.4 | -22.1 | -19.4 |
| rank_objective | -14.8 | -0.6 | -24.9 | -14.8 | -9.1 | -1.9 |
| moe_regime | -19.2 | -1.6 | -14.8 | -9.9 | -15.7 | -15.6 |
| moe_tier | -23.2 | +5.3 | -24.8 | -14.3 | -26.5 | -33.0 |
| top_one | -6.5 | -13.1 | -9.4 | -12.5 | -8.3 | -10.9 |

Every variant is negative in both halves and in every quarter except `moe_tier`, positive in
2022-Q4 (+5.3 bps) and the worst in 2023-Q4 (-33.0 bps). Worst drawdowns are -87.9% to -96.4%.

### Legs and funding

| Variant | Long gross / net bps | Short gross / net bps | Forced exits |
|---|---|---:|---:|
| small_trees | +10.38 / -8.65 | +1.10 / -21.09 | 15 |
| shallow_trees | +2.53 / -16.45 | +1.01 / -21.26 | 15 |
| rank_objective | +12.44 / -3.63 | +0.53 / -18.32 | 6 |
| moe_regime | +8.77 / -10.18 | +5.70 / -15.38 | 12 |
| moe_tier | +2.03 / -17.93 | -0.55 / -20.89 | 12 |
| top_one | +11.97 / -5.98 | +7.25 / -14.27 | 5 |

Both legs lose after costs in all six variants. Long gross is +2.0 to +12.4 bps and short gross is
-0.6 to +7.3 bps; costs overwhelm both. Funding per trade ranges from -1.70 to +1.42 bps
(average -0.80 bps) and does not explain the losses.

## Reading

- **No tree tuning helped.** The baseline was +5.98 gross / -13.75 net. Smaller trees netted
  -14.87 and depth-2 trees -18.86, both worse; pruning the model did not fix costs. Hand tuning on
  these years now has six more looks against it.
- **Ranking objective was the best 3+3 variant on net (-10.97) but not a pass.** Gross +6.49 and
  funding +1.42 helped, yet it is still about 11 bps short of zero per trade, loses in all six
  quarters, and its pooled rank correlation is -0.003.
- **Mixture of experts did not create an edge.** `moe_regime` had gross +7.24 and net -12.78,
  slightly better than baseline net but still far below zero; rank correlation +0.031. `moe_tier`
  was worst with gross +0.74 and net -19.41. Both experts' training sets stayed well above the
  10,000-row fallback floor in every quarter (smallest regime fold 25,534 rows; smallest tier fold
  63,736 rows), so no fallback was used.
- **`top_one` was best on gross (+9.61) and net (-10.13), still a clear fail.** Concentrating on
  the single best long and single worst short improves trimmed net to -6.75 and passes the random
  control mark (-10.13 vs control 97.5th percentile -12.21), but gross is still roughly half the
  ~19 bps round-trip cost; both halves and all quarters are negative and the 99.17% interval
  [-23.58, +2.55] is far from above zero.
- **The ceiling of this family is the cost gap.** Best gross across all variants is +9.61 bps per
  trade against ~18.9 bps of fees, spread and slippage (plus funding near zero). Tree shape,
  ranking objective and routing changed the ranking only by a few bps; none closes a ~9-10 bps
  per-trade gap.

## Boundary kept

No variant passed, so the sealed period **2024-01-01 to 2025-05-31 was not downloaded or opened**,
the day-trade robot stays off, and no second version is tried on 2022-2023. Any further search on
these years is overfitting ("viciado"). The honest remaining options, each needing its own
pre-registered protocol and still unproven:

1. **Execution cost**: simulate maker/limit entries and exits with conservative fill and
   adverse-selection rules (queue/through-touch fill model) to see whether realistic execution
   cuts the ~19 bps round trip; do not assume maker fills at mid.
2. **Live forward paper test**: record order-flow/book data that does not exist for free
   historically, fix a protocol before looking, and run forward on paper.
3. **Longer holding period**: not day trade, and needs its own test.

## Reproduce

```bash
cd research
uv run python daytrade_experts.py                  # six variants, about 1-2 min after cache
uv run pytest tests/test_daytrade_experts.py tests/test_daytrade_futures.py -q
uv run ruff check daytrade_experts.py daytrade_futures.py tests/test_daytrade_experts.py \
  tests/test_daytrade_futures.py
```

Saved artifacts are in `.tmp/fut_intraday/experts/` (`results.json`, `results.md`, per-variant
trades and predictions).
