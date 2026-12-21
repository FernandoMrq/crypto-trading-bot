# Laya evaluation

Status: **insufficient data** (2026-12-21). No `laya-train` run was started; the
promotion verdict is therefore none yet, not `promoted` and not `not promoted`.

## Gate result

The gate in `research/laya_compare.py` stops before any dry-run or fine-tune when
fewer than 5,000 trainable items (`win`, `loss`, `unsellable`) have sanitized token
text. Dataset `22a347e6eb175c9dfd5b7a71815f954769bb002fd1674329154cf9968cb5d0e0`
was built from 2026-12-19T00:00Z to 2026-12-21T19:00Z:

```bash
cd research
uv run python laya_compare.py gate \
  --dataset /tmp/opencode/cryptobot-eval/datasets/22a347e6eb175c9dfd5b7a71815f954769bb002fd1674329154cf9968cb5d0e0
```

| Input | Needed | Available on 2026-12-21 |
|---|---|---|
| Trainable items with sanitized text (`win` / `loss` / `unsellable`) | ≥ 5,000 | **6** (2 / 1 / 3) |
| Trainable items without text | — | 3,205 |
| Total trainable items | — | 3,211 (`win` 618, `loss` 263, `unsellable` 2,330) |
| All dataset rows | — | 100,331 (`no_fill` 65,405, `unknown` 31,715 excluded from training) |
| Decision | — | **`insufficient data`** |

The dataset has token text only when a point-in-time `TokenSnapshot` existed at or
before the decision clock. Snapshot-only features are missing on 99.6% of rows, and
only 6 trainable rows carried a snapshot name or symbol, so the text gate fails even
though the snapshot collector is now running. `no_fill` and `unknown` rows are excluded
and never counted toward the gate.

## Harness now in place

`research/laya_compare.py` implements the evaluation protocol with injectable
predictors, so tests never call a model or a network:

- Metrics per variant and fold: Brier, log loss, ECE, per-class scored and approved
  rates, `unsellable` approved count/share, coverage and abstention rate, confident-wrong
  counts, and realized/expected net BNB from `labels.net_bnb`.
- Variants: `zero_shot_floor`, `laya_alone`, `numeric_alone` and
  `numeric_plus_laya_feature`.
- Promotion rule: `numeric_plus_laya_feature` must beat `numeric_alone` on both Brier
  and realized net per buy in a majority of folds, without increasing approved
  `unsellable` buys; otherwise it is `not promoted`. Laya can only be a feature or veto,
  never widen risk or approve a rejected trade.

## Variant table

| Variant | Status | Brier | Log loss | ECE | Coverage | Approved `unsellable` | Net BNB/buy | Confident-wrong |
|---|---|---|---|---|---|---|---|---|
| `zero_shot_floor` | not run | — | — | — | — | — | — | — |
| `laya_alone` | not run | — | — | — | — | — | — | — |
| `numeric_alone` | not run | — | — | — | — | — | — | — |
| `numeric_plus_laya_feature` | not run | — | — | — | — | — | — | — |

## Optional offline benchmark

Jev and Gemini Decision 2 remain optional offline benchmarks only, never imported by
tests or by the bot runtime. They were not run in this evaluation; the gate stopped
the Laya work before any model comparison, and no external model was consulted for a
verdict.

## What was not measured

- **Zero-shot `english` floor**: not measured; no Laya call was made.
- **`laya-train --dry-run` and checkpoint revision**: not run (gate failed).
- **Fine-tuning**: not run; no local GPU or Kaggle job was started.
- **Three-variant comparison and calibration report**: not run; no scores exist to compare.
- **Promotion decision**: `insufficient data`; Laya is not promoted and no Laya
  score may be wired into the bot or the Rust port on this evidence.

## When to rerun

Rerun when a dataset built from collected data with snapshots has at least 5,000
trainable items with sanitized text in its training folds. Build the `laya-train`
JSONL, measure the zero-shot floor, run `laya-train --dry-run`, fine-tune, then
compare all four variants on the same temporal folds with the promotion rule above.
