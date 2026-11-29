# Model card: calibrated gradient-boosted entry signal (`model_signal`)

Plan: `.docs/plans/2026-11-28-signal-model-and-laya-advisor.plan.md`, slices `gbt-training` and `rust-inference-signal`.

## Verdict

**Inconclusive under the risk engine; no edge established.**

- **Under the real risk engine every strategy makes 0 trades** on all three validation folds (net 0.0 BNB each, tied with `no_trade`). The promotion rule ("beats `no_trade` and the best baseline, net of costs, in the majority of folds") is therefore not met, and cannot be judged yet. Cause: the collected data has no token snapshots and no klines, so tax is unknown and the risk engine rejects every buy (`risk: HighTax`; some `LowLiquidity`).
- Risk limits were not relaxed to manufacture trades.
- A labelled diagnostic (risk replaced by approve-all) shows the model ranking opportunities well in this simulator. See "Diagnostic" below: it is not tradable and does not count toward promotion.
- **Needed to decide:** days of collection with token snapshots (tax, sellability, LP burn) and Binance klines, so that `filtered_new_pair` and the risk engine have evidence to work with, plus a larger sample than 1,116 trainable rows over 3 folds.

## Data

- Dataset id `680ed16a6285d6d83c16a2ea5e4073a4b156498325e4e961483e8b2d66b5ae9d`, built by `cryptobot dataset build --from 1795392000000 --to 1795996800000` (2026-11-23 to 2026-11-30) from the copy of `~/.local/share/cryptobot.bak-20261129-0225`. Rebuilding gave the same id.
- Feature manifest sha256 `1b6982e6be5459349c27fa657a4f168e6ea5bb52be58cf831039c623301c549f`; 39 features. 100% missing in this data: all 12 kline features, `buy_tax_bps`, `sell_tax_bps`, `sellable`, `lp_burned_share_bps`, `snapshot_method`, all 3 creator features. Those columns carry no information for the model (and no range is recorded for them).
- 14,576 decision points: `win` 287, `loss` 174, `unsellable` 655, `no_fill` 11,918 (82%), `unknown` 1,542 (open horizon, in no fold).
- Horizon 1,860,000 ms, embargo 1,860,000 ms, 3 walk-forward folds (equal row counts, so the validation blocks are ~3 h, ~3 h and ~5 days of wall clock).

## Training

- Target: positive = `win`; negatives = `loss` and `unsellable` (kept as a negative, counted separately). `no_fill` (no fresh reserves, nothing could be bought) and `unknown` are excluded from training and evaluation, and counted per fold below. `model_signal` mirrors this: it only acts where a buy is possible.
- Model: LightGBM binary classifier per fold, trained on that fold's train rows only; missing features are NaN. ONNX export through `onnxmltools` (`TreeEnsembleClassifier`), output = raw P(win). Calibration is not in the graph.
- Hyperparameters: 16-point grid chosen by mean log loss on the **first half** (by time) of each validation block; chosen `num_leaves 8, n_estimators 60, learning_rate 0.1, min_child_samples 10` (log loss 0.321). Capped at 100 trees because tract's tree op is roughly quadratic in the tree count (200 trees: p50 865 us).
- Calibration: Platt or isotonic, picked by out-of-sample Brier (two time blocks, each calibrated on the other), fitted on the same first half. **All reported metrics are on the second half** (never used to choose or fit anything). Folds 2 and 3 chose Platt, fold 1 isotonic.
- Seed 7. Same seed and dataset gave identical metrics and byte-identical ONNX files (test).
- Library versions: python 3.13.5, lightgbm 4.7.0, numpy 2.5.5, scikit-learn 1.9.1, onnx 1.23.2, onnxmltools 1.16.0, onnxruntime 1.32.0 (also recorded in each `model.json`).

### Per-fold metrics (second half of each validation block)

| Fold | Train rows (win / loss / unsell.) | Excluded in train: no_fill | Valid classes: win / loss / unsell. / no_fill | Eval rows (positives) | Base rate | Brier base-rate-only | Brier raw | Brier calibrated | ECE raw | ECE calibrated | Precision at top decile | Calibrator |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 1 | 389 (95 / 39 / 255) | 2,535 | 63 / 42 / 130 / 3,023 | 118 (33) | 0.280 | 0.2015 | 0.1052 | 0.1124 | 0.0936 | 0.0806 | 0.909 (10 of 11) | isotonic |
| 2 | 630 (159 / 77 / 394) | 5,219 | 57 / 37 / 137 / 3,028 | 116 (28) | 0.241 | 0.1831 | 0.0561 | 0.0562 | 0.0724 | 0.0721 | 1.000 (11 of 11) | platt |
| 3 | 849 (215 / 115 / 519) | 8,405 | 63 / 52 / 110 / 3,034 | 113 (25) | 0.221 | 0.1723 | 0.0845 | 0.1032 | 0.0516 | 0.0974 | 0.909 (10 of 11) | platt |

`unknown` is 0 in every fold (such rows belong to no fold; 1,542 overall). Top decile is ranked by the raw score.

Reading it honestly:

- Brier is far below the base-rate-only Brier, so the model separates wins from non-wins.
- **Calibration did not help.** On the held-out half calibrated Brier is equal or worse than raw in every fold (fold 3: 0.0845 to 0.1032) and ECE got worse in fold 3. With ~115 calibration rows and a base rate that drifts between halves, the calibrators mostly fit noise. The exported calibrated probability is what the spec asks for; the raw score is the better-measured one here.
- Each eval half has 113 to 118 rows with 25 to 33 positives, so every figure has wide uncertainty (one row is ~0.9 points of precision).
- Reliability (calibrated, eval half; bins with rows): fold 2 `[0.0,0.1)` n=70 predicted 0.033 observed 0.014; `[0.9,1.0]` n=7 predicted 0.932 observed 1.0. Fold 3 `[0.5,0.6)` n=6 predicted 0.552 observed 0.167; `[0.9,1.0]` n=14 predicted 0.940 observed 0.929. Full tables: `research/artifacts/680ed16a6285/report.json` (git-ignored).
- Expected value per buy after costs (training means from `model.json`): mean win +0.00289 / +0.00285 / +0.00286 BNB; mean non-win -0.0099 / -0.0097 / -0.0096 BNB (folds 1/2/3). Break-even probability is ~0.77, so the EV rule is stricter than the 0.5 floor.
- Rows passing both thresholds (p >= 0.5 and EV > 0) on the eval halves: 19, 16, 21; their mean realised net result per buy: +0.0013, +0.0021, +0.0009 BNB. Mean over all eval rows: about -0.006 BNB per buy.

### What drives the model (read this before trusting the numbers)

Gain importance, measured on 200-tree models of the same family (an earlier grid before the tree cap; not re-measured on the exported 60-tree models): `liquidity_bnb` (18 to 23%), `sells_60s` (18 to 21%), `buys_60s` (8 to 16%), `largest_buyer_share`, `buy_volume_bnb_60s` account for most of it. In the labels, `unsellable` is decided by the fill model's sellability rule (needs observed sells by other addresses and a 0.1 WBNB liquidity floor). The model is probably re-learning that **simulator rule** from `sells_*` and `liquidity_bnb`, not discovering a market edge. Whether the same rule holds on-chain is exactly what the missing token snapshots would test.

## Comparison on the validation fold ranges

Replay of each fold's validation range (`cryptobot replay --from <valid_from> --to <valid_to> --model-dir artifacts/680ed16a6285/fold_<k>`), each fold with its own model, net of the fill model's costs (4-block latency, 1,500 bps slippage cap, 0.01 BNB per buy, shared exits), seed 0, config as committed. Ranges: fold 1 `[1795496916000, 1795507710000)`, fold 2 `[1795507710000, 1795518630000)`, fold 3 `[1795518630000, 1795996800000)`.

### With the risk engine (the result that counts)

| Fold | Strategy | Intents | Filled orders | Net BNB | Rejected |
|---|---|---|---|---|---|
| 1 | no_trade | 0 | 0 | 0 | |
| 1 | buy_every_new_pair | 152 | 0 | 0 | HighTax 130, LowLiquidity 22 |
| 1 | filtered_new_pair | 0 | 0 | 0 | |
| 1 | model_signal | 34 | 0 | 0 | HighTax 34 |
| 2 | no_trade | 0 | 0 | 0 | |
| 2 | buy_every_new_pair | 152 | 0 | 0 | HighTax 128, LowLiquidity 24 |
| 2 | filtered_new_pair | 0 | 0 | 0 | |
| 2 | model_signal | 33 | 0 | 0 | HighTax 33 |
| 3 | no_trade | 0 | 0 | 0 | |
| 3 | buy_every_new_pair | 168 | 0 | 0 | HighTax 158, LowLiquidity 10 |
| 3 | filtered_new_pair | 0 | 0 | 0 | |
| 3 | model_signal | 47 | 0 | 0 | HighTax 47 |

All four strategies finish at exactly 0 BNB in every fold: the comparison is **inconclusive** and the promotion rule is **not met** ("no edge found" is not claimed either; there are no trades to judge).

### DIAGNOSTIC ONLY: risk replaced by approve-all (`--diagnostic-no-risk`), not tradable

This shows ranking quality in the simulator, not what could be bought: it ignores the unknown-tax, liquidity, exposure and daily-loss limits. Run folders say `kind: diagnostic_no_risk` and `diagnostic_no_risk: true`.

| Fold | Strategy | Intents | Filled | Closed | Win rate | Net BNB | Unsellable |
|---|---|---|---|---|---|---|---|
| 1 | buy_every_new_pair | 298 | 213 | 145 | 0.331 | -0.8874 | 84 |
| 1 | filtered_new_pair | 0 | 0 | 0 | | 0 | 0 |
| 1 | model_signal | 67 | 64 | 33 | 0.909 | +0.0421 | 3 |
| 2 | buy_every_new_pair | 293 | 210 | 141 | 0.340 | -0.8848 | 82 |
| 2 | filtered_new_pair | 0 | 0 | 0 | | 0 | 0 |
| 2 | model_signal | 65 | 64 | 32 | 0.969 | +0.0698 | 1 |
| 3 | buy_every_new_pair | 336 | 247 | 168 | 0.321 | -0.8830 | 89 |
| 3 | filtered_new_pair | 0 | 0 | 0 | | 0 | 0 |
| 3 | model_signal | 94 | 89 | 47 | 0.830 | +0.0506 | 5 |

(`no_trade` is 0 in all folds.) In this diagnostic `model_signal` beats `no_trade` and the best baseline in 3 of 3 folds, but only because it avoids the simulator's unsellable pairs, which the baselines buy; `filtered_new_pair` never trades without snapshots. This cannot be traded as is, and the replay starts each range cold: pairs created shortly before a validation range are not seen, and the ranges are short (3 h, 3 h, 5 d).

Signals are auditable: each intent's reason carries `model`, `manifest`, `age_index`, `probability`, `min_probability`, `expected_value_bnb`, `min_expected_value_bnb`.

## Inference

- `crates/model`: pure-Rust `tract-onnx` 0.23.11 (not `ort`, which downloads a native library at build time). Real round trip verified: LightGBM to ONNX (`TreeEnsembleClassifier`) to tract, NaN inputs included.
- Parity (`cargo test -p model --test parity`): raw score within 1e-6 of onnxruntime (fixture, 40 rows incl. missing values; max diff ~1.2e-7) and within 1e-5 of LightGBM float64; calibrated probability within 1e-9 given the same raw score, for both Platt and isotonic; end to end within 1e-6.
- Refusals: feature manifest hash mismatch, modified `model.onnx` (hash in `model.json`), model inputs not equal to the manifest's columns, unknown required feature.
- `NoOpinion` (never a buy): missing required feature (`liquidity_bnb`, `age_blocks`, configurable), non-finite value, value outside the training min/max plus 10% of its width.
- **Latency** of one prediction (39 features, 60 trees x 8 leaves, release build, 20,000 calls, `cargo test --release -p model --test parity latency -- --ignored --nocapture`), machine under load average ~15 on 16 cores because of other jobs: p50 90 to 139 us over 8 runs; p99 146 to 635 us in 7 of 8 runs, and one run with p99 4.15 ms and max 8 ms (scheduler noise, not repeated). Target (p99 under 1 ms) met on typical runs, **not guaranteed under load**. The small fixture model (25 trees): p50 15 us, p99 19 us.

## Not tested / limits

- No token snapshots, no klines in the data: tax, sellability, LP burn, creator and market features are all missing here. The model has never seen them, and neither has the risk engine.
- One week of data, one market regime; 1,116 trainable rows in total; eval halves of ~115 rows.
- The calibrated probabilities are not demonstrably better than raw (see above); thresholds (0.5, EV > 0) were fixed in advance, not tuned.
- Training labels come from the fill model, not from real fills; no on-chain or fork test of the sellability rule the model seems to learn.
- Hyperparameters were chosen on validation folds (first halves), as the plan specifies; the holdout (2027-06-01..07-01) was never touched, and no final model on all data was trained.
- Replay latency, slippage and gas are the configured pessimistic model only; no sweep was run for `model_signal`.
- Inference latency under a quiet machine was not measured separately; the live code path (`paper`) is not in this tree.

## Reproduce

```bash
cryptobot dataset build --from 1795392000000 --to 1795996800000 --data-dir <copy> --out-dir <dir> --runs-dir <dir>
cd research && uv run python train_gbt.py train --dataset <dir>/680ed16a... --out artifacts --seed 7
cryptobot replay --strategy model_signal --from <valid_from> --to <valid_to> --data-dir <copy> \
  --model-dir research/artifacts/680ed16a6285/fold_<k> [--diagnostic-no-risk]
uv run python train_gbt.py fixture --out ../crates/model/tests/fixtures   # parity fixture
```
