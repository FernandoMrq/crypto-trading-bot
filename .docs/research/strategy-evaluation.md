# Strategy evaluation

Date: 2026-12-21. Verdict: **insufficient data** overall (H1 survival screen
`insufficient data`; H2/H3 flow and buyer quality `not supported`). These are
**offline evidence only, not a tradable verdict**; the locked holdout was not touched.

## Dataset and protocol

- Dataset: `22a347e6eb175c9dfd5b7a71815f954769bb002fd1674329154cf9968cb5d0e0`,
  built from 2026-12-19T00:00Z to 2026-12-21T19:00Z.
- Rows: 100,331 total (`win` 618, `loss` 263, `unsellable` 2,330, `no_fill` 65,405,
  `unknown` 31,715). Trainable rows exclude `no_fill` and `unknown`.
- Three walk-forward folds from `folds.parquet`; each fold trains only on its `train`
  role, calibrates on a chronological 20% tail of those train rows, and scores only
  its `valid` role. Validation rows never enter fit or calibration. The locked holdout
  is not in these folds and was never opened.
- Baseline uses the 39 shipped features; enriched adds the three point-in-time
  flow/buyer features (`avg_buy_bnb_since_creation`, `repeat_buyer_share`,
  `buyer_hhi`). Both use the same LightGBM parameters (fixed before validation, seed 7)
  through `research/train_gbt.py`, and the same calibration code.
- Reproduce:
  ```bash
  cd research
  uv run python strategy_eval.py \
    --dataset /tmp/opencode/cryptobot-eval/datasets/22a347e6eb175c9dfd5b7a71815f954769bb002fd1674329154cf9968cb5d0e0 \
    --out /tmp/opencode/cryptobot-eval/strategy-report.json
  ```

Flow/buyer features were present on 97.4% / 91.6% / 94.7% of trainable validation
rows in folds 1 / 2 / 3 (their 85.6% overall missing share is dominated by excluded
`no_fill`/`unknown` rows), so the flow comparison is not blocked by feature sparsity.

## H1 survival screen (snapshot veto vs approve-all)

Screen conditions: all four snapshot features known and `sellable == 1`,
`buy_tax_bps <= 500`, `sell_tax_bps <= 500`, `lp_burned_share_bps >= 5000`. Missing
snapshot values veto a row in live use, but the evaluation only judges a fold when at
least 100 trainable validation rows have every condition known.

| Fold | Trainable valid rows | Snapshot-covered rows | Status | Eligible rows |
|---|---|---|---|---|
| 1 | 1,229 | 0 | `insufficient data: snapshot coverage 0 < 100` | — |
| 2 | 580 | 3 | `insufficient data: snapshot coverage 3 < 100` | — |
| 3 | 377 | 0 | `insufficient data: snapshot coverage 0 < 100` | — |
| Total | 2,186 | 3 (0.14%) | `insufficient data` | not reported |

Snapshot-only features are missing on 99.6% of all dataset rows. With no fold reaching
the coverage floor, the screen's eligible rows, unsellable share and net result are not
estimated and no edge is claimed. This is **lack of snapshot evidence**, not evidence
that the survival screen fails; rerun once snapshot coverage is substantial.

## H2/H3 flow and buyer-quality comparison

Values are validation-fold metrics. Brier shows raw → calibrated; EV/row is expected
net BNB per validation row from training-fold win/non-win means; net/buy and net total
are realized BNB on approved rows (`score >= 0.5`).

| Fold | Valid rows | Model | Cal. | Brier (raw → cal.) | Log loss | ECE | EV BNB/row | Approved | Approved unsellable | Net BNB/buy | Net BNB total |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 1 | 1,229 | Baseline | isotonic | 0.07399 → 0.08449 | 0.32891 | 0.05946 | -0.007729 | 166 | 23 | +0.001092 | +0.181353 |
| 1 | 1,229 | + Flow/buyer | isotonic | 0.08087 → 0.08920 | 0.36862 | 0.06462 | -0.007860 | 168 | 26 | +0.000861 | +0.144658 |
| 2 | 580 | Baseline | platt | 0.09113 → 0.08945 | 0.29045 | 0.04022 | -0.007193 | 114 | 22 | -0.000295 | -0.033679 |
| 2 | 580 | + Flow/buyer | isotonic | 0.09352 → 0.09088 | 0.33779 | 0.03270 | -0.007153 | 97 | 17 | -0.000009 | -0.000904 |
| 3 | 377 | Baseline | platt | 0.07078 → 0.07136 | 0.23303 | 0.03487 | -0.008119 | 51 | 10 | -0.000838 | -0.042719 |
| 3 | 377 | + Flow/buyer | platt | 0.06704 → 0.06811 | 0.21962 | 0.03433 | -0.007982 | 57 | 12 | -0.001028 | -0.058576 |

Validation classes per fold: fold 1 has 250 `win` / 77 `loss` / 902 `unsellable`;
fold 2 has 122 / 49 / 409; fold 3 has 51 / 47 / 279. Fit/calibration rows were
784/197, 1,772/444 and 2,235/559 respectively.

Fold decisions (all three must beat baseline: Brier, EV/row and realized net/buy):

| Fold | Brier better | EV/row better | Net/buy better | Fold better |
|---|---|---|---|---|
| 1 | no | no | no | no |
| 2 | no | yes | yes | no |
| 3 | yes | yes | no | no |

`better_folds = 0 / 3` (majority requires 2). Approved `unsellable` totals tie at 55
each, so the safety guard is not violated, but the enriched model never beats baseline
on all three criteria in any fold. Two of three folds have worse calibrated Brier, and
fold 3 improves Brier/EV while approving more unsellable buys (12 vs 10) and lower
realized net per buy. Verdict: **`not supported`** for H2/H3 on this sample.

## Verdict and caveats

- Overall verdict: **`insufficient data`** (H1 insufficient; H2/H3 not supported).
- This is offline evidence from one short window (100,331 rows, 2,186 trainable
  validation rows, high `unsellable` share), not a tradable verdict. The locked holdout
  remains untouched (`holdout_touched: false`).
- Sparse snapshots are the blocker for H1; more collected days with point-in-time
  snapshots are needed before judging the survival filter or the Laya text gate.
- H2/H3 did not show a majority-fold gain on these folds even where flow/buyer features
  were present; a longer sample and more folds are needed before reconsidering them.

## Next-step recommendation

Do not start the Rust port (`crates/model`, `crates/strategies`, `crates/bot`,
`laya-rust`/ONNX) yet. Keep the collector running, accumulate snapshots and retrain
language/text coverage, rerun the Laya gate (needs ≥5,000 trainable items with text)
and this strategy evaluation on a longer walk-forward dataset, and only revisit the
port or any promotion after those verdicts are `supported`/`promoted`. No live risk,
strategy or bot code changes are justified by this evidence.
