# Day-trade learner, second optimization round: fee check and confidence filter (2026-12-24)

Written before running the four variants below. Continues `daytrade-experts.md` after all six
variants failed on the 2022-07-01 to 2023-12-31 walk-forward. The user asked to verify the fees
and run more tests.

## Fee check (2026-12-24)

- Binance USDⓈ-M Futures regular user (VIP 0): maker **0.02% = 2 bps** per side, taker
  **0.05% = 5 bps** per side, on notional; 10% discount when the fee is paid from BNB in the
  futures wallet (maker 1.8 bps, taker 4.5 bps). Funding is separate and already included from
  real settlements in this dataset. Sources: Binance USDⓈ-M fee page / Futures fee FAQ and a
  dated 2026 review of the FAQ (checked 2026-12-24).
- The previous rounds' **8/11 bps per side** were **not** pure Binance fees: they were the
  5 bps taker fee plus an assumed **3 or 6 bps of spread/slippage** by coin liquidity rank.
  For accounting transparency, old results are re-scored below at fee-only and fee+1 bp
  slippage scenarios, but no old variant is treated as passing.

## New test: confidence filter on frozen predictions

Data and signals are frozen from the previous round: same 2022-07-01 to 2023-12-31 quarterly
walk-forward, same 60 features, same six predicted quarters, no retraining, no sealed data.
Two prediction saves are used: the baseline L2 model (`top_one-pred.npy`, same predictions as
the original learner and `top_one`) and the lambdarank model (`rank_objective-pred.npy`).

At each decision slot (00/08/16 UTC), let `spread` be the predicted top-3 mean minus bottom-3
mean for 3+3 variants, or max minus min for the 1+1 variant, over eligible coins with finite
predictions. Within each quarter, the first 10 slots are warmup (no trade). For every later slot,
the threshold is the q-quantile (q = 0.50 or 0.75) of all **earlier** slot spreads in the same
quarter, expanded causally; trade only if the current spread is at or above that threshold.
Equal notional legs, entries/exits, forced-exit rule and real funding are unchanged.

Four variants (each one look; total 10 looks on this development period including the six earlier
variants):

| Variant | Predictions | Legs | Spread filter |
|---|---|---|---|
| rank_quarter | rank_objective | 3 long + 3 short | top 25% (q=0.75) within quarter |
| rank_half | rank_objective | 3 long + 3 short | top 50% (q=0.50) within quarter |
| base_quarter | baseline L2 | 3 long + 3 short | top 25% (q=0.75) within quarter |
| base_top1_half | baseline L2 | 1 long + 1 short | top 50% (q=0.50) within quarter |

Costs: base **6 bps per side** (5 bps taker fee + 1 bp slippage/spread, no BNB discount); stress
**11 bps per side** (5 bps fee + 6 bps slippage/spread, the old dear-tier assumption); plus real
funding. Maker-fee scenarios (2 bps/side and 1.8 bps/side) are reported for information only and
are not assumed to fill. Intervals are weekly-block bootstrap (10,000 draws, seed 7, whole UTC
weeks) at **99.5% two-sided** (tails 0.25%) to correct for all 10 looks.

Pass mark (all required, same shape as before):
1. at least 1,500 trades and 60 weeks;
2. mean net per trade above zero and the 99.5% lower bound above zero;
3. positive mean net in 2022-H2 and in 2023;
4. positive after removing the best 1% and worst 1% of trades;
5. 99.5% lower bound above zero under stress 11 bps per side;
6. mean net above the 97.5th percentile of a matched random control (same selected slot hours,
   same number of long/short legs, base cost/funding, 1,000 draws);
7. worst drawdown of compounded slot equity above -40%.

If none passes, the day-trade robot stays off and the sealed period 2024-01 to 2025-05 stays
closed. If one passes every mark, this document and its code are frozen with that winner and the
sealed period is opened once, as before; a pass goes to paper "in test", never directly to real
money.
