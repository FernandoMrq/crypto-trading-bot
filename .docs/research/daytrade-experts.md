# Day-trade learner, optimization round (2026-12-23)

Continuation requested by the user after the first 30-futures 8-hour learner failed
(`daytrade-futures-ml-results.md`): train more, tune the trees by hand, and test a fast router
with several specialist models (mixture of experts). Written before running any variant.

Everything here is **development** on 2022-07-01 to 2023-12-31, the same walk-forward used once
before. That period has already been looked at, so nothing here is proof: all six variants count
as looks, intervals are corrected for six tries (99.17% two-sided = tails 0.4167%), and the sealed
period 2024-01 to 2025-05 stays closed unless one variant passes every mark below; then it is a
single frozen confirmation.

Data, universe, features (60), label (next 8 h return minus the equal-weight universe mean),
quarterly walk-forward with 8-hour label embargo, 3 long + 3 short at 00/08/16 UTC, 8-hour hold,
8/11 bps per side by monthly volume rank, and real funding are unchanged from
`daytrade-futures-ml.md`. Reference: the original model netted -13.75 bps per trade over 9,876
trades (rank correlation +0.027).

## Six variants (each one look)

1. **small_trees** - baseline features/target, LightGBM L2 with smaller, more regularized trees:
   `num_leaves=8`, `max_depth=4`, `min_child_samples=5000`, `n_estimators=150`,
   `learning_rate=0.02`, `colsample_bytree=0.7`, `subsample=0.7`, `subsample_freq=1`,
   `reg_lambda=1.0`, seed 7.
2. **shallow_trees** - hand-pruned to depth two: `num_leaves=4`, `max_depth=2`,
   `min_child_samples=5000`, `n_estimators=300`, `learning_rate=0.03`, `colsample_bytree=0.8`,
   `subsample=0.8`, `subsample_freq=1`, `reg_lambda=1.0`, seed 7.
3. **rank_objective** - LightGBM `lambdarank` on within-hour quintiles of the target (0..4),
   grouped by decision hour, `num_leaves=15`, `n_estimators=100`, `learning_rate=0.02`,
   `min_child_samples=2000`, `label_gain=[0,1,3,7,15]`, seed 7; same trading rule.
4. **moe_regime** - four baseline-parameter experts by a two-bit router known at the decision:
   market 24 h return (`mean_ret_288`) sign and market 24 h volatility (`mean_vol_288`) above or
   below the median of the training window. Each expert trains only on its regime's past rows
   (fallback to all rows if under 10,000 rows). Router is two comparisons.
5. **moe_tier** - two baseline-parameter experts by coin cost tier (volume rank 1..15 against
   16..30); each trains on its tier's past rows; the router is the coin's tier.
6. **top_one** - original baseline model (same predictions as the failed run); at each slot long
   only the single highest predicted coin and short only the single lowest (2 trades per slot).

## Pass mark for a variant (same strictness as before, corrected for six tries)

1. at least 1,500 trades and 60 weeks;
2. mean net per trade above zero and the 99.17% weekly-block bootstrap lower bound above zero;
3. mean net positive in 2022-H2 and in 2023;
4. positive after removing the best 1% and after removing the worst 1% of trades;
5. 99.17% lower bound above zero under 15 bps per side;
6. mean net above the 97.5th percentile of a matched random control (same slot hours, same
   number of long and short legs, same costs/funding, 1,000 draws);
7. worst drawdown of compounded slot equity above -40%.

Reported for every variant: trades, gross, net, 97.5% and 99.17% intervals, halves, trimmed,
stress, funding, rank correlation, drawdown, worst quarter, and whether it passed. If none passes,
the day-trade robot stays off and no sealed data is opened. If one passes, this document is
frozen with that winner and the sealed 2024-01 to 2025-05 period is opened once.
