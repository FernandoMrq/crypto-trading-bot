# Laya evaluation

Status: **insufficient data** (2026-12-21; rerun 2026-12-25). No `laya-train` run was started; the
promotion verdict is therefore none yet, not `promoted` and not `not promoted`.

## Gate result (2026-12-21)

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

## Rerun gate (2026-12-25 UTC)

Decision: **`insufficient data`**, 4,873 of 5,000 trainable items with text (127 short).
Dataset `d127a3521f282fd021518e922a1da17c9b23c1eb2d71879d872303ad3ba5ccc7`, range
2026-12-19T00:00Z to 2026-12-25T02:00Z, committed `config/`, holdout not touched. `to` was
fixed before the count was known and was not moved afterwards. No zero-shot call, dry-run or
fine-tune was started.

```bash
cryptobot dataset build --from 2026-12-19T00:00:00Z --to 2026-12-25T02:00:00Z \
  --data-dir ~/.local/share/cryptobot --config-dir config \
  --out-dir /tmp/opencode/laya-eval/datasets --runs-dir /tmp/opencode/laya-eval/runs --progress
cd research
DATASET=/tmp/opencode/laya-eval/datasets/d127a3521f282fd021518e922a1da17c9b23c1eb2d71879d872303ad3ba5ccc7
uv run python laya_compare.py gate --dataset $DATASET
uv run python laya_dataset.py --dataset $DATASET --out /tmp/opencode/laya-eval/jsonl
```

The binary was the release build of 2026-12-23 (SHA-256 `6688ea13…`, the one
`cryptobot-robot@` runs). All three commands exited 0.

| Input | Total | `win` | `loss` | `unsellable` |
|---|---|---|---|---|
| Trainable items | 8,317 | 1,654 | 538 | 6,125 |
| With sanitized text | **4,873** | 1,006 | 267 | 3,600 |

All rows: 230,093, of which 127,995 have text; `no_fill` 189,202 and `unknown` 32,574 are
excluded from training.

| Fold | Role | Trainable items | With text |
|---|---|---|---|
| 1 | train | 2,761 | 4 |
| 1 | valid | 1,512 | 911 |
| 2 | train | 4,251 | 899 |
| 2 | valid | 1,408 | 1,359 |
| 3 | train | 5,650 | 2,243 |
| 3 | valid | 2,636 | 2,599 |

Training folds are cumulative, so their counts overlap and must not be added.

Why text is missing: of the 3,444 trainable items without it, 3,377 belong to pairs whose
first snapshot arrived after the decision clock (median 12 h late) and 67 to pairs never
snapshotted. Almost every stored snapshot has a name or symbol. Coverage by decision day:

| Day (UTC) | 12-19 | 12-20 | 12-21 | 12-22 | 12-23 | 12-24 | 12-25 (2 h) |
|---|---|---|---|---|---|---|---|
| Trainable items | 1,643 | 441 | 1,372 | 1,316 | 1,502 | 1,964 | 79 |
| With text | 2 | 0 | 232 | 1,142 | 1,491 | 1,932 | 74 |

Timely snapshots now cover about 99% of trainable items, which adds 1,500 to 1,900 items with
text per day, so the total should pass within hours of new data.

**Open before the next rerun:** `laya_compare.py gate` counts the whole dataset, while "When
to rerun" below asks for 5,000 items in the training folds. The largest training fold has
2,243, and fold 1 would train on 4 items with text. A pass on the total alone would not give
every fold usable training text; decide which count binds, and whether the range should start
at 2026-12-22, before looking at the next result.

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
