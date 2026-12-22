# `model_signal` retrained on the collected data, by scenario

## Verdict: not established. Do not trade this model.

**In the simulator the retrained model is positive out of sample.** Net +1.16 mBNB per 10 mBNB buy
[+0.78, +1.53], win rate 0.86, 1,456 attempts over 14 days, positive in 3 of 3 folds. Among gated
pairs it is +1.18 [+0.73, +1.62], against -4.69 for buying every gated pair.

| Rule (fixed before the results) | Outcome |
|---|---|
| 1. Offline edge | **Passes** |
| 2. Cost robust | **Fails**: latency 20 blocks +0.20 [-0.26, +0.65]; 5% extra slippage per side +0.06 [-0.28, +0.40]; 20% unknown tax -2.17 [-2.71, -1.60] |
| 3. Replay with the risk engine | Passes on its own: 282 closed trades, +0.93 BNB over the validation blocks; 89 test-window buys, +0.33 BNB |

Edge needs rules 1 and 2, so it is not established. Rule 3 does not rescue it.

**What the gains are made of** (post hoc audit, below):

- **Pump and drain.** 1,438 of the 1,456 bought pairs lose over 80% of their liquidity within an
  hour, at a median of 645 s after creation. The model buys at 2 minutes and mostly leaves at the
  +50% take-profit before the drain (replay: 3,167 of 3,758 exits are take-profit fills, median
  hold 247 s; 435 end rugged).
- **One launch script dominates.** 979 of the 1,456 pairs open with exactly 6.17 BNB.
- **The risk engine does not stop it.** 56 of its 89 approved test-window buys open at that 6.17 BNB.
  They pass because tax is measured (zero on 281 of the 283 approved buys over the validation
  blocks), liquidity is above 2 BNB and sells are observed.
- **The simulator cannot show the adversary.** It replays history, so whoever runs the script never
  reacts to our buy (early drain, blacklist, tax change). No replay can answer that; a fork test
  or a very small live probe could, and either is a separate decision.

**Did it only re-learn the simulator's sellability rule?** Not only: the result holds among pairs
that already pass the rule at decision time. But the label `unsellable` mostly means "nobody traded
afterwards": 5,302 of the 9,211 `buy_every_new_pair` buys carry it although a snapshot says the
token is sellable. So the baselines' losses are probably overstated, and part of the model's margin
over them is avoiding that label.

**Scenarios in short.** Positive in up, flat and down markets (weaker when down: +0.67 against +1.40
up for BNB), at quote liquidity from 2 BNB upward (it buys nothing below), at ages 2, 5 and 15
minutes (60 has too few), and on 13 of 14 days. The 12-18 UTC block has an interval that crosses zero.

## Protocol (fixed on 2026-12-21, before any test result was computed)

The only numbers seen before writing this were class counts and missing shares of a one-day
timing build (2026-12-10).

### Data and training

- Range `[2026-11-23T00:00Z, 2026-12-22T00:00Z)`: every closed day collected so far.
- Dataset: `cryptobot dataset build` with the committed configuration. Three walk-forward folds by
  equal labelled-row count, embargo 1,860,000 ms (equal to the label horizon).
- Training: `research/train_gbt.py` unchanged, seed 7. It picks hyperparameters and the calibrator on
  the first half of each validation block.

### Test rows (out of sample)

- Fold `k` is tested on decisions in `[last calibration decision + embargo, valid_to)`: the second
  half of its validation block, purged by one embargo (`train_gbt.py` itself leaves no gap between
  the two halves). Rows of class `unknown` are excluded.
- Each fold uses its own model. Results are pooled across folds.

### Policies

- `model_signal`: the strategy's rule as committed. `p_calibrated >= 0.5`, `EV > 0` (training means),
  required features present, no feature outside the training range plus 10%. One buy per pair, at
  the first decision age (2, 5, 15, 60 min) where it fires and a buy could be sent.
- `no_trade`: zero.
- `buy_every_new_pair`: first of the 2 and 5 minute points where a buy could be sent (the dataset
  approximation of its 2 to 10 minute window).
- `filtered_new_pair`: the same, plus liquidity >= 2 BNB, measured tax <= 500 bps, LP burned >= 50%
  and sell evidence (a `sellable = yes` snapshot, or no `no` snapshot and >= 3 observed sells).
- A trade attempt is a row where the label's probe sent a buy: `win`, `loss`, `unsellable`, or
  `no_fill` with a non-zero result (sent, reverted, gas paid). `no_fill` with zero result was never
  sent and is not a trade. Net result is the label's, after the fill model's costs, 0.01 BNB per buy.
  Win rate is the share of attempts with a positive result.

### Sellability-rule test

The simulator calls a position `unsellable` when it sees fewer than 3 sells or less than 0.1 WBNB of
liquidity. **Gate** (known at decision time): at least 3 sells of the token observed in the pair up
to the decision, and `liquidity_bnb >= 0.1`. Every headline result is also reported among gated rows
only, against `buy_every_gated` (buy the first gated point of each pair: the rule with no model).

### Uncertainty

95% percentile bootstrap, resampling whole UTC days (2,000 resamples, seed 7). A cell with fewer
than 30 trade attempts or fewer than 5 days is marked `insufficient data`.

### Scenarios (test rows only)

- **Regime**: BNB and BTC return over the trailing 24 h of closed 1m bars: `up` > +1%, `down` < -1%,
  otherwise `flat`. Volatility: standard deviation of 1m log returns over the same 24 h, `high` if
  above the median of hourly samples from 2026-08-25 to 2026-11-23 (before the sample).
- **Liquidity at decision** (BNB): `< 0.1`, `0.1-2`, `2-10`, `10-50`, `>= 50`.
- **Pair age at decision**: 2, 5, 15, 60 minutes, each as its own policy (buy only at that age).
- **Hour of day** (UTC): 00-06, 06-12, 12-18, 18-24.
- **Costs**, same test rows and same models, labels recomputed by the simulator: latency 8 blocks;
  latency 20 blocks; unknown tax 2,000 bps per side; combined (latency 20, tax 2,000, gas 3 gwei).
  Plus an analytic 5% extra slippage per side on the default labels (not a simulator run).
- **Stability**: per UTC day.

### Verdict rule

1. **Offline edge**: `model_signal` has at least 30 attempts over at least 5 days, the lower bound of
   its net BNB per attempt is above zero both on all test rows and among gated rows, and it beats the
   best baseline's net total in at least 2 of 3 folds.
2. **Cost robust**: the lower bound stays above zero in every cost scenario.
3. **Tradable**: the replay with the real risk engine closes at least 30 trades with positive net.

"Edge supported offline" needs 1 and 2; "tradable" also needs 3. Anything else is "not established".
No threshold, risk limit or scenario definition changes after test results are seen.

## Deviations and additions after the protocol

- **Frozen copy of the data.** The build read `.tmp/newcoins/data`: one uncompressed Parquet file per
  table and day, klines filtered to BNB and BTC 1m. A one-day build from it gave byte-identical
  features, labels, folds and text to a build from the live folder.
- **Purged test window**, as written above; `train_gbt.py` was not changed.
- **Single-day cells** resample pairs instead of days (they had no interval at all), and the per-day
  table flags `insufficient data` by attempt count only.
- **Post hoc audit** added after the first results. It changes no rule or verdict.
- **`filtered_new_pair`**: the dataset version only looks at the 2 and 5 minute points (11 buys). Use
  the replay, which looks at every tick: 68 closed trades, -0.148 BNB, negative in all 3 folds.

## Data

Dataset `2dc19c2f79b9`: 897,725 decision points. `win` 10,990, `loss` 4,774, `unsellable` 32,513, `no_fill` 759,720 (85%, no buy filled), `unknown` 89,728 (open horizon or a data gap; in no fold).

| Feature group | Features | Missing share |
|---|---|---|
| age | 1 | 0.0% |
| buyers | 5 | 67.0% |
| creator | 3 | 91.3% |
| flow windows | 12 | 27.8% |
| liquidity and reserve change | 4 | 65.4% |
| market klines | 12 | 4.8% |
| snapshot (tax, sellable, LP) | 5 | 97.0% |

Rows per UTC day of decision:

| Day | Rows | win | loss | unsellable | no_fill | unknown |
|---|---|---|---|---|---|---|
| 11-23 | 50 | 3 | 2 | 5 | 40 | 0 |
| 11-24 | 20594 | 491 | 255 | 1116 | 18732 | 0 |
| 11-25 | 20946 | 546 | 263 | 1176 | 18961 | 0 |
| 11-26 | 22883 | 515 | 237 | 1164 | 20967 | 0 |
| 11-27 | 36052 | 530 | 282 | 1090 | 34150 | 0 |
| 11-28 | 30056 | 439 | 247 | 1218 | 28152 | 0 |
| 11-29 | 27907 | 218 | 203 | 697 | 25677 | 1112 |
| 11-30 | 37594 | 205 | 172 | 593 | 34504 | 2120 |
| 12-01 | 38947 | 382 | 157 | 922 | 34784 | 2702 |
| 12-02 | 38171 | 394 | 174 | 1068 | 34276 | 2259 |
| 12-03 | 30618 | 351 | 140 | 1116 | 26647 | 2364 |
| 12-04 | 23081 | 380 | 149 | 1024 | 20264 | 1264 |
| 12-05 | 22315 | 393 | 183 | 1172 | 20567 | 0 |
| 12-06 | 23621 | 403 | 182 | 1186 | 21408 | 442 |
| 12-07 | 23692 | 408 | 157 | 1265 | 20906 | 956 |
| 12-08 | 31250 | 383 | 184 | 1349 | 26055 | 3279 |
| 12-09 | 27119 | 393 | 171 | 1362 | 23442 | 1751 |
| 12-10 | 35082 | 488 | 179 | 1595 | 31183 | 1637 |
| 12-11 | 35295 | 429 | 184 | 1527 | 30459 | 2696 |
| 12-12 | 35642 | 444 | 123 | 1488 | 32142 | 1445 |
| 12-13 | 42561 | 375 | 97 | 1090 | 29181 | 11818 |
| 12-14 | 47173 | 347 | 130 | 991 | 32750 | 12955 |
| 12-15 | 33689 | 488 | 161 | 1384 | 30062 | 1594 |
| 12-16 | 37615 | 508 | 171 | 1605 | 32552 | 2779 |
| 12-17 | 37289 | 412 | 164 | 1457 | 33000 | 2256 |
| 12-18 | 31180 | 412 | 135 | 1345 | 26782 | 2506 |
| 12-19 | 28399 | 318 | 141 | 1188 | 24187 | 2565 |
| 12-20 | 32053 | 92 | 19 | 330 | 5335 | 26277 |
| 12-21 | 46851 | 243 | 112 | 990 | 42555 | 2951 |

## Model

| Fold | Train rows | Train base rate | Test window (UTC) | Calibrator | Top gain features (share) |
|---|---|---|---|---|---|
| 1 | 11983 | 0.253 | 12-05 06:24 to 12-08 15:32 | platt | `avg_buy_bnb_since_creation` 8%, `buy_volume_bnb_300s` 7%, `buy_volume_bnb_60s` 3% |
| 2 | 24525 | 0.241 | 12-11 14:15 to 12-15 02:50 | platt | `avg_buy_bnb_since_creation` 6%, `buy_volume_bnb_300s` 6%, `buys_300s` 5% |
| 3 | 36769 | 0.233 | 12-17 19:01 to 12-21 23:28 | isotonic | `avg_buy_bnb_since_creation` 4%, `buy_volume_bnb_60s` 4%, `buys_300s` 7% |

Row-level metrics on the test rows (`win` against `loss` and `unsellable`):

| Rows | Fold | n | Base rate | Brier, base rate | Brier raw | Brier calibrated | AUC | Precision, top decile | Top decile net, mBNB |
|---|---|---|---|---|---|---|---|---|---|
| all | 1 | 6239 | 0.220 | 0.1728 | 0.0819 | 0.0823 | 0.934 | 0.831 (n=623) | +0.75 |
| all | 2 | 6079 | 0.232 | 0.1782 | 0.0950 | 0.0972 | 0.921 | 0.867 (n=607) | +1.37 |
| all | 3 | 5691 | 0.200 | 0.1610 | 0.0703 | 0.0686 | 0.948 | 0.893 (n=569) | +1.59 |
| all | all | 18009 | 0.218 | 0.1709 | 0.0826 | 0.0830 | 0.933 | 0.858 (n=1800) | +1.16 |
| gated | 1 | 4560 | 0.252 | 0.1885 | 0.0954 | 0.0956 | 0.920 | 0.825 (n=456) | +0.65 |
| gated | 2 | 4460 | 0.278 | 0.2023 | 0.1132 | 0.1162 | 0.906 | 0.886 (n=446) | +1.59 |
| gated | 3 | 4022 | 0.221 | 0.1722 | 0.0797 | 0.0779 | 0.936 | 0.910 (n=402) | +1.76 |
| gated | all | 13042 | 0.251 | 0.1882 | 0.0967 | 0.0972 | 0.920 | 0.866 (n=1304) | +1.22 |

## Policies on the test rows

`*` marks `insufficient data` (fewer than 30 attempts or 5 days).

| Policy | n | Net per attempt, mBNB [95% CI] | Total BNB | Win rate | Unsellable share | Fold 1 total (n) | Fold 2 total (n) | Fold 3 total (n) |
|---|---|---|---|---|---|---|---|---|
| `no_trade` | 0 | - | 0 | - | - | 0 | 0 | 0 |
| `buy_every_gated` | 7046 | -4.69 [-5.00, -4.43] | -33.074 | 0.40 | 0.52 | -11.354 (2487) | -10.058 (2370) | -11.662 (2189) |
| `buy_every_new_pair` | 9211 | -5.90 [-6.21, -5.65] | -54.357 | 0.33 | 0.63 | -18.727 (3276) | -16.919 (3039) | -18.711 (2896) |
| `filtered_new_pair` | 11* | -0.67 [-3.00, +0.36] | -0.007 | 0.45 | 0.09 | - (0) | -0.007 (10) | -0.000 (1) |
| `model_signal` | 1456 | +1.16 [+0.78, +1.53] | +1.687 | 0.86 | 0.12 | +0.281 (486) | +0.684 (429) | +0.721 (541) |
| `model_signal_gated` | 1296 | +1.18 [+0.73, +1.62] | +1.535 | 0.86 | 0.13 | +0.193 (439) | +0.653 (401) | +0.689 (456) |

Test rows: 307,762, of which 15,667 pass the gate. `model_signal` buys by age: {'15m': 24, '2m': 1290, '5m': 136, '60m': 6}; 1178 of 1456 pass the gate; only 60 had a measured tax at decision time.

## Scenarios

Same policy, sliced by an attribute of the buy. Intervals resample days; a cell covering one day resamples pairs (every attempt is a different pair).

### (a) BNB trend, trailing 24 h

| Slice | `model_signal` n | Net per attempt, mBNB [95% CI] | Total BNB | Win rate | Gated model n | Gated model net [CI] | `buy_every_gated` n | Its net [CI] |
|---|---|---|---|---|---|---|---|---|
| up | 549 | +1.40 [+0.74, +1.88] | +0.767 | 0.87 | 491 | +1.34 [+0.49, +1.97] | 2718 | -4.65 [-5.19, -4.27] |
| flat | 476 | +1.33 [+0.83, +2.10] | +0.631 | 0.87 | 431 | +1.38 [+0.76, +2.28] | 2050 | -4.48 [-4.97, -3.92] |
| down | 431 | +0.67 [+0.25, +1.13] | +0.288 | 0.82 | 374 | +0.75 [+0.23, +1.44] | 2278 | -4.94 [-5.37, -4.60] |

### (a) BNB volatility

| Slice | `model_signal` n | Net per attempt, mBNB [95% CI] | Total BNB | Win rate | Gated model n | Gated model net [CI] | `buy_every_gated` n | Its net [CI] |
|---|---|---|---|---|---|---|---|---|
| low | 156* | +2.32 [+1.65, +2.87] | +0.361 | 0.93 | 146* | +2.53 [+1.99, +2.85] | 836* | -4.26 [-5.33, -3.95] |
| high | 1300 | +1.02 [+0.68, +1.38] | +1.325 | 0.85 | 1150 | +1.01 [+0.58, +1.46] | 6210 | -4.75 [-5.08, -4.46] |

### (a) BTC trend, trailing 24 h

| Slice | `model_signal` n | Net per attempt, mBNB [95% CI] | Total BNB | Win rate | Gated model n | Gated model net [CI] | `buy_every_gated` n | Its net [CI] |
|---|---|---|---|---|---|---|---|---|
| up | 622 | +1.39 [+0.88, +1.82] | +0.866 | 0.87 | 561 | +1.36 [+0.68, +1.95] | 3074 | -4.65 [-5.09, -4.32] |
| flat | 316 | +1.46 [+0.74, +2.05] | +0.462 | 0.89 | 279 | +1.54 [+0.70, +2.16] | 1397 | -4.58 [-5.04, -4.03] |
| down | 518 | +0.69 [+0.24, +1.08] | +0.359 | 0.82 | 456 | +0.75 [+0.25, +1.24] | 2575 | -4.81 [-5.32, -4.35] |

### (a) BTC volatility

| Slice | `model_signal` n | Net per attempt, mBNB [95% CI] | Total BNB | Win rate | Gated model n | Gated model net [CI] | `buy_every_gated` n | Its net [CI] |
|---|---|---|---|---|---|---|---|---|
| high | 1456 | +1.16 [+0.78, +1.53] | +1.687 | 0.86 | 1296 | +1.18 [+0.73, +1.62] | 7046 | -4.69 [-5.00, -4.43] |

Volatility thresholds (1m log-return std, median of the pre-sample quarter): BNB 0.000497, BTC 0.000504. Every test row is above the BTC threshold, so that split says nothing.

### (b) Quote liquidity at decision (BNB)

| Slice | `model_signal` n | Net per attempt, mBNB [95% CI] | Total BNB | Win rate | Gated model n | Gated model net [CI] | `buy_every_gated` n | Its net [CI] |
|---|---|---|---|---|---|---|---|---|
| <0.1 | 0 | - | - | - | 0 | - | 0 | - |
| 0.1-2 | 0 | - | - | - | 0 | - | 53 | -8.46 [-9.48, -6.02] |
| 2-10 | 535 | +0.99 [+0.45, +1.42] | +0.531 | 0.85 | 535 | +0.99 [+0.45, +1.42] | 1882 | -4.60 [-5.59, -3.93] |
| 10-50 | 797 | +1.13 [+0.63, +1.65] | +0.903 | 0.85 | 638 | +1.18 [+0.52, +1.84] | 4643 | -4.95 [-5.14, -4.72] |
| >=50 | 124 | +2.03 [+1.29, +2.65] | +0.252 | 0.92 | 123 | +2.03 [+1.26, +2.65] | 468 | -2.07 [-2.63, -1.45] |
| unknown | 0 | - | - | - | 0 | - | 0 | - |

### (c) Pair age at decision (buy only at that age)

| Slice | `model_signal` n | Net per attempt, mBNB [95% CI] | Total BNB | Win rate | Gated model n | Gated model net [CI] | `buy_every_gated` n | Its net [CI] |
|---|---|---|---|---|---|---|---|---|
| 2m | 1290 | +1.09 [+0.68, +1.49] | +1.400 | 0.86 | 1055 | +1.01 [+0.51, +1.52] | 5603 | -4.50 [-4.92, -4.13] |
| 5m | 282 | +1.97 [+1.56, +2.32] | +0.556 | 0.93 | 229 | +1.95 [+1.38, +2.42] | 5665 | -9.00 [-9.11, -8.90] |
| 15m | 85 | +1.43 [+0.69, +2.10] | +0.121 | 0.84 | 85 | +1.43 [+0.69, +2.10] | 1546 | -6.09 [-6.31, -5.84] |
| 60m | 7* | +0.87 [-1.29, +3.02] | +0.006 | 0.57 | 7* | +0.87 [-1.29, +3.02] | 233 | -3.87 [-4.92, -2.82] |

### (d) Hour of day (UTC)

| Slice | `model_signal` n | Net per attempt, mBNB [95% CI] | Total BNB | Win rate | Gated model n | Gated model net [CI] | `buy_every_gated` n | Its net [CI] |
|---|---|---|---|---|---|---|---|---|
| 00-06 | 373 | +1.25 [+0.72, +1.75] | +0.464 | 0.87 | 326 | +1.11 [+0.48, +1.67] | 1732 | -4.80 [-5.11, -4.47] |
| 06-12 | 379 | +1.22 [+0.66, +1.93] | +0.462 | 0.86 | 339 | +1.28 [+0.54, +2.04] | 1724 | -4.38 [-4.77, -3.97] |
| 12-18 | 300 | +0.74 [-0.21, +1.55] | +0.222 | 0.83 | 273 | +0.97 [-0.07, +1.84] | 1685 | -4.70 [-5.37, -4.11] |
| 18-24 | 404 | +1.33 [+0.95, +1.79] | +0.538 | 0.87 | 358 | +1.33 [+0.89, +1.84] | 1905 | -4.88 [-5.26, -4.49] |

### (e) Costs

| Cost case | `model_signal` n | Net per attempt, mBNB [95% CI] | Total BNB | Win rate | Gated model net [CI] | `buy_every_new_pair` net [CI] |
|---|---|---|---|---|---|---|
| default | 1456 | +1.16 [+0.78, +1.53] | +1.687 | 0.86 | +1.18 [+0.73, +1.62] | -5.90 [-6.21, -5.65] |
| combined | 1456 | -2.36 [-2.74, -1.93] | -3.438 | 0.17 | -2.49 [-2.92, -2.00] | -7.50 [-7.72, -7.33] |
| extra 5% slippage per side (analytic) | 1456 | +0.06 [-0.28, +0.40] | +0.090 | 0.85 | +0.08 [-0.33, +0.48] | -6.34 [-6.62, -6.11] |
| lat20 | 1456 | +0.20 [-0.26, +0.65] | +0.285 | 0.74 | +0.23 [-0.34, +0.77] | -6.41 [-6.69, -6.16] |
| lat8 | 1456 | +0.86 [+0.45, +1.27] | +1.252 | 0.83 | +0.88 [+0.37, +1.36] | -6.07 [-6.36, -5.81] |
| tax2000 | 1456 | -2.17 [-2.71, -1.60] | -3.166 | 0.51 | -2.33 [-2.91, -1.70] | -7.52 [-7.67, -7.35] |

Each day has fewer than 5 days by construction, so the flag in (f) follows the attempt count only.

### (f) Per UTC day

| Slice | `model_signal` n | Net per attempt, mBNB [95% CI] | Total BNB | Win rate | Gated model n | Gated model net [CI] | `buy_every_gated` n | Its net [CI] |
|---|---|---|---|---|---|---|---|---|
| 2026-12-05 | 85 | +0.15 [-1.07, +1.26] | +0.012 | 0.79 | 77 | +0.04 [-1.17, +1.19] | 555 | -4.68 [-5.22, -4.18] |
| 2026-12-06 | 144 | +0.83 [+0.03, +1.60] | +0.120 | 0.83 | 131 | +0.79 [-0.11, +1.59] | 710 | -4.36 [-4.82, -3.88] |
| 2026-12-07 | 158 | +0.79 [+0.02, +1.48] | +0.125 | 0.84 | 143 | +0.60 [-0.27, +1.38] | 711 | -4.42 [-4.90, -3.94] |
| 2026-12-08 | 99 | +0.24 [-0.84, +1.27] | +0.024 | 0.80 | 88 | +0.01 [-1.07, +1.11] | 511 | -4.92 [-5.48, -4.37] |
| 2026-12-11 | 49 | +0.81 [-0.61, +2.08] | +0.040 | 0.84 | 47 | +0.71 [-0.73, +1.94] | 300 | -3.64 [-4.40, -2.89] |
| 2026-12-12 | 128 | +2.13 [+1.48, +2.71] | +0.273 | 0.92 | 120 | +2.14 [+1.41, +2.76] | 774 | -4.31 [-4.80, -3.83] |
| 2026-12-13 | 119 | +2.36 [+1.62, +2.99] | +0.281 | 0.92 | 112 | +2.53 [+1.83, +3.13] | 622 | -3.99 [-4.54, -3.43] |
| 2026-12-14 | 106 | +0.98 [+0.08, +1.87] | +0.104 | 0.86 | 97 | +0.93 [-0.06, +1.89] | 581 | -4.67 [-5.19, -4.12] |
| 2026-12-15 | 27* | -0.44 [-2.63, +1.54] | -0.012 | 0.70 | 25* | -0.41 [-2.70, +1.79] | 93 | -4.75 [-6.10, -3.41] |
| 2026-12-17 | 46 | +0.29 [-1.29, +1.66] | +0.013 | 0.78 | 39 | -0.09 [-1.99, +1.56] | 146 | -5.30 [-6.32, -4.30] |
| 2026-12-18 | 221 | +1.00 [+0.35, +1.63] | +0.221 | 0.85 | 197 | +1.16 [+0.53, +1.78] | 751 | -4.94 [-5.41, -4.46] |
| 2026-12-19 | 131 | +1.92 [+1.27, +2.45] | +0.251 | 0.92 | 109 | +2.28 [+1.73, +2.75] | 640 | -5.51 [-5.99, -5.00] |
| 2026-12-20 | 43 | +1.90 [+0.82, +2.80] | +0.082 | 0.93 | 35 | +2.06 [+0.83, +2.91] | 171 | -4.87 [-5.82, -3.87] |
| 2026-12-21 | 100 | +1.53 [+0.62, +2.30] | +0.153 | 0.88 | 76 | +1.87 [+0.94, +2.63] | 481 | -5.86 [-6.44, -5.34] |

## Replay with the real engine

`cryptobot replay` over each fold's whole validation block (it includes the calibration half) and, from the same runs, the buys made in the test window only. `no_trade` is zero.

| Strategy | Risk engine | Fold | Closed | Win rate | Net BNB | Test-window buys | Their net BNB | Intents rejected |
|---|---|---|---|---|---|---|---|---|
| `buy_every_new_pair` | on | 1 | 64 | 0.36 | -0.312 | 18 | -0.064 | DailyLossLock 3829, HighTax 5046, LowLiquidity 1375, MaxOpenPositions 55 |
| `buy_every_new_pair` | on | 2 | 130 | 0.47 | -0.479 | 73 | -0.253 | DailyLossLock 5698, HighTax 2688, LowLiquidity 667, MaxOpenPositions 62 |
| `buy_every_new_pair` | on | 3 | 83 | 0.37 | -0.408 | 38 | -0.233 | DailyLossLock 3779, HighTax 4840, LowLiquidity 963, MaxOpenPositions 67 |
| `buy_every_new_pair` | off (diagnostic) | 1 | 10133 | 0.26 | -70.353 | 4643 | -31.503 | - |
| `buy_every_new_pair` | off (diagnostic) | 2 | 9082 | 0.27 | -61.639 | 4870 | -31.733 | - |
| `buy_every_new_pair` | off (diagnostic) | 3 | 9645 | 0.23 | -70.868 | 5620 | -42.336 | - |
| `filtered_new_pair` | on | 1 | 17 | 0.41 | -0.021 | 0 | +0.000 | - |
| `filtered_new_pair` | on | 2 | 36 | 0.39 | -0.077 | 15 | -0.003 | - |
| `filtered_new_pair` | on | 3 | 15 | 0.20 | -0.050 | 7 | -0.007 | - |
| `model_signal` | on | 1 | 62 | 0.94 | +0.238 | 1 | +0.004 | HighTax 1271 |
| `model_signal` | on | 2 | 147 | 0.90 | +0.427 | 66 | +0.257 | HighTax 792 |
| `model_signal` | on | 3 | 73 | 0.95 | +0.261 | 22 | +0.065 | HighTax 1413 |
| `model_signal` | off (diagnostic) | 1 | 1332 | 0.84 | +1.057 | 500 | +0.322 | - |
| `model_signal` | off (diagnostic) | 2 | 938 | 0.88 | +1.483 | 532 | +0.930 | - |
| `model_signal` | off (diagnostic) | 3 | 1486 | 0.87 | +1.903 | 705 | +1.029 | - |

Test-window buys pooled over folds:

| Run | n | Net per attempt, mBNB [95% CI] | Total BNB | Win rate |
|---|---|---|---|---|
| buy_every_new_pair (no risk) | 15133 | -6.98 [-7.34, -6.63] | -105.572 | 0.25 |
| buy_every_new_pair (risk engine) | 129 | -4.27 [-5.86, -3.34] | -0.550 | 0.42 |
| filtered_new_pair (no risk) | 22* | -0.46 [-1.98, +0.70] | -0.010 | 0.55 |
| filtered_new_pair (risk engine) | 22* | -0.46 [-1.98, +0.70] | -0.010 | 0.55 |
| model_signal (no risk) | 1737 | +1.31 [+0.95, +1.65] | +2.281 | 0.87 |
| model_signal (risk engine) | 89 | +3.66 [+3.09, +3.98] | +0.326 | 0.94 |

## Post hoc audit: what was bought

**Added after the first results were seen**, to test them. It changes no threshold, policy or verdict rule. Snapshots are read at any time after the fact (they are not features).

| Check, over the bought pairs | `model_signal` | `buy_every_new_pair` |
|---|---|---|
| Buys | 1456 | 9211 |
| With any token snapshot | 1362 | 8614 |
| Snapshot says sellable: yes / no | 1343 / 19 | 8504 / 106 |
| Measured tax <= 5% / measured | 1362 / 1362 | 8600 / 8610 |
| Labelled `unsellable` though a snapshot says sellable | 168 | 5302 |
| Most common token bytecodes (pairs) | [920, 162, 82] | [4097, 1188, 739] |
| Most common opening liquidity, BNB (pairs) | 6.17: 979, 25.0: 89, 8.0: 22 | 6.17: 2288, 17.64: 1375, 27.64: 667 |
| Liquidity falls below 20% of peak within 1 h | 1438 | 8907 |
| Median seconds from creation to that fall | 645 | 671 |

Repeat operator: the pair shares its opening liquidity (to 0.01 BNB), or a wallet that sells without the router, with at least 20 bought pairs.

| Policy | Pairs | n | Net per attempt, mBNB [95% CI] | Total BNB | Win rate |
|---|---|---|---|---|---|
| `buy_every_new_pair` | repeat_operator | 8310 | -6.10 [-6.41, -5.84] | -50.656 | 0.32 |
| `buy_every_new_pair` | other_pairs | 901 | -4.11 [-4.69, -3.45] | -3.700 | 0.40 |
| `model_signal` | repeat_operator | 1111 | +1.12 [+0.72, +1.56] | +1.247 | 0.86 |
| `model_signal` | other_pairs | 345 | +1.27 [+0.66, +1.79] | +0.440 | 0.85 |

Buys the risk engine approved (test window): 89; repeat operator 56; opening liquidity 56 at 6.17 BNB, 4 at 25.0 BNB, 1 at 15.07 BNB; 84 collapse within 1 h (median 663 s). Parity: the replay also bought 1456 of the 1456 pairs of the dataset policy.

## Limits

- **29 days, 14 of them tested.** Intervals resample days and say nothing about the operator
  stopping or changing the script, which is the main risk.
- **Tax was unknown at decision time** for 1,396 of the 1,456 buys, and the model trained with 97% of
  snapshot features missing. The assumed 10% per side looks pessimistic against later snapshots (all
  measured buys are at or below 5%); the absence of an adversary is optimistic.
- **Cost cases** relabel the same rows with the same models; nothing was retrained. The extra
  slippage case is analytic.
- **Hyperparameters** are picked on the calibration halves of all folds together, so fold 1's choice
  saw later data. The chosen point (8 leaves, 100 trees, 30 child samples, rate 0.1) sits at the tree cap.
- **Calibration did not help**: Brier 0.0830 calibrated against 0.0826 raw. Fold 2 is under-confident.
- **No buy, no opinion**: 85% of decision points had no filled buy.
- **Not done**: no fork or live test, no `cargo test` (no Rust file changed), holdout untouched.
- **Reporting bug seen, not fixed**: `gap_report` in `crates/sim/src/report.rs` adds a negative span
  when one gap sits inside another, so `total_gap_ms` in replay output can be negative. Labels do not
  use it.

## Reproduce

```bash
# 1. Frozen copy, then the default dataset and the four cost variants (about 2.5 h on a busy machine)
research/.venv/bin/python .tmp/newcoins/prep.py && cp ~/.local/share/cryptobot/manifest.jsonl .tmp/newcoins/data/
bash .tmp/newcoins/build-all.sh   # writes the cost-variant configs first
# 2. Models (deterministic: a second run gave byte-identical files)
cd research && uv run python train_gbt.py train --dataset ../.tmp/newcoins/ds-default/2dc19c2f* \
  --out artifacts --seed 7 && cd ..
# 3. Replays per fold, with and without the risk engine
bash .tmp/newcoins/replays.sh
# 4. Tables (a second run gave byte-identical report.json and tables.md)
bash .tmp/newcoins/scen.sh ../.tmp/newcoins/out
```

The scripts live in `.tmp/newcoins/` (git-ignored). The evaluation itself is
`research/newcoins_scenarios.py`; models are in `research/artifacts/2dc19c2f79b9/` (git-ignored).
