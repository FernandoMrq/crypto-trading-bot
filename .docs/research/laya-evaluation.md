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

## H4 v2 prospective protocol (frozen 2026-12-25 before any new look)

Status: **prospective amendment**, written from observed snapshot availability and code audit
only. On 2026-12-25 no new count, label, model score, training, upload or threshold search was
done. This supersedes the H4 v1 gate/evaluation sequence for all future looks. H4 v1 and its
two failures are preserved above: 6/5,000 text items on 2026-12-21 and 4,873/5,000 on
2026-12-25. No v1 result is reinterpreted or rerun.

### Frozen inputs

Base repository commit at freeze: `f3f2600fc5551e0464a282e12a7e2f63982da705`.

| File | SHA-256 |
|---|---|
| `config/features.toml` | `2fd6b168681a8bc7bd3a98458f9ede7c9822574394d34b07d30595cddaf9dce0` |
| `config/labels.toml` | `49b08aa8517f909658925cc5641d2c1930b7e8d83f9929cf0e2fc3179a7a3d89` |
| `config/strategies.toml` | `8d3f8be1c208f7c598f2c4dd1a2cea7cdba658fcc840b67781a7c949287f8524` |
| `config/sim.toml` | `faf35ab8ff014962b48fee5a5a4252e5c070ac35d52a438239773bc352f5183f` |
| `config/holdout.toml` | `cf83403dd7872f1c9ca829c32408ae6d16e3335e2fe83f4f22eedabeb1c45d74` |
| `config/risk.toml` | `9d3d9be9697a7be71c63e64873bd12abf7ff00f96992c7f6da663eee3a9c77e7` |
| `config/alerts.toml` | `0e14aa6fd35c6b441e2f68a2ffdfa378fbbf7daf27dfe3971f9c27bb6dddc952` |

These config files and the effective feature/label/split definitions are frozen. Code,
dataset, model, score and artifact hashes/versions are recorded in the run manifest before
scoring; there is no post-result protocol edit.

### Schedule, range and artifacts

- Build range starts `2026-12-22T00:00:00Z` (after the snapshot delay fix). First exclusive end
  is `2027-01-12T00:00:00Z`; execute at 02:00Z once ingestion covers that cutoff.
- If counts fail, the only allowed retry is exclusive end `2027-01-19T00:00:00Z` at 02:00Z
  with the same start, then stop. Never move cutoffs for late execution or retry on
  performance. No look or training happens on 2026-12-25.
- Use the documented `cryptobot dataset build` on an authorized consistent snapshot; keep
  durable private output outside the repo and tmpfs under `/home/fernando/laya-eval/`
  (`datasets/`, `jsonl/`, `scores/`, `checkpoints/`, `reports/`). Hash the input manifest,
  dataset files, config and model artifacts before scoring.

### Data, split and gate (G2/G3)

- Use the original 3 walk-forward folds from the dataset. Keep labels `win`, `loss`,
  `unsellable`; a row is text-eligible when its sanitized `token_name` or `token_symbol` is
  present. `<missing>` is a placeholder only for a missing field; no retrospective text.
  Count exclusions and classes explicitly.
- For each fold, sort train rows by decision time then `row_id`; reserve the latest 20% for
  calibration with time ties kept together, and the earlier 80% for fit. Purge the earlier
  side for a 31-minute embargo and for any pair appearing in the later partition at both
  boundaries (fit|calibration and train|validation).
- Gate requires, in **each fold after purges**, all 3 classes present in each partition and
  at least 5,000 fit rows, 500 calibration rows and 1,000 validation rows. Total counts are
  descriptive only; never count repeated roles. All variants use the same eligible row IDs.
  Sidecar identity is `(dataset_id, fold, role, row_id, state_sha256)`; mismatched or
  duplicate IDs reject scoring.
- Also report full-stream numeric decisions with a missing-text bypass as a sensitivity
  check, flagging that the Rust model currently calls Laya even when both text fields are
  missing.

### Numeric baseline, Laya model and resources (G1/G5)

- Numeric first: `strategy_eval.DEFAULT_HP` and seed, `train_gbt.fit` with fit-only means and
  ranges, mirroring `crates/model/src/signal.rs` required/finite/range checks, `p >= 0.5` and
  `EV > 0`. If fewer than 30 distinct numeric buy pairs occur in any fold, skip Laya tuning
  as insufficient and trigger the exploratory fallback below.
- Pin Laya 0.6.0 from `convaiinnovations/laya` commit
  `55cf4c4ebb4ebe31b2550e8bdf3bd21b99753851` in a private copy. Keep all 42 features, the
  Rust state and the exact `QUESTION`.
- Count real encoded lengths including the normalized question and specials with
  `common.state_room`. Use `max_len = 640` globally; raise to 768 only on overflow before
  scoring, and stop if unsupported or any truncation occurs. Verify the longest state
  forward. Score zero-shot floor and tuned models identically with
  `Agent.predict_batch(max_len=...)`; skip `laya-evals` and server changes.
- Raw floor has no calibration. Dry-run (`laya.train.dry_run`) reports counts/updates only.
  Fine-tune on fit only with
  `TrainConfig(calib_frac=0, seed=0, epochs=4, micro_batch=4, grad_accum=16, max_len=L)`;
  do not pass `--eval` on the outer validation. Fit separate Platt calibration on the
  calibration tail for tuned Laya `p(win)` and numeric `p(win)`; save coefficients.
  No validation selection or calibration.
- Private Kaggle recipe: verify the dataset and notebook are private before upload; no
  secrets. One T4; time fold 1 first, then the remaining folds sequentially from a fresh
  base; allow one OOM retry at 2x32; cap total at 9 GPU-hours including retries; no paid
  compute and no `--freeze-encoder`. Score locally after download and hash verification.
- Never repair port 8000. Before any paper replay, require later `POST /v1/systemone` revision,
  preprocessing, calibration and decision parity. Until then the Rust runtime is unchanged.

### Variants, metrics and promotion rule (G4)

Variants: `numeric_alone`, `zero_shot_floor`, `laya_alone`, `numeric_with_laya_veto`.
The veto removes numeric buys iff calibrated `p(win) < 0.5`; `NoOpinion` passes through.
The numeric forecast stays unchanged and the action mask is reported separately. Promotion
concerns the veto policy only; the veto cannot improve Brier by construction.

Report per fold and pooled: paired Brier, log loss, ECE, base rate, per-class and
confident-wrong errors, coverage, approval counts, unsellable count/share, net per buy and
total net BNB. Require 100% valid offline forecasts on eligible text IDs, report policy
abstentions separately, and reject score files with missing/duplicate IDs, mismatched hashes
or invalid probabilities.

The veto is a **paper replay candidate only** if, in each fold, it retains at least 50% of
numeric buys and at least 30 distinct bought pairs with no worse unsellable count or share;
it strictly improves BOTH net/buy and total net in the same at least 2 of 3 folds; pooled net
is positive; and the lower bound of a paired 95% bootstrap CI (2,000 resamples by pair, seed
0) for pooled total delta is positive. Otherwise `not promoted`/`insufficient data` as
applicable. `numeric_plus_laya_feature` is deferred entirely to a future study requiring
purged forward inner OOF scores, matched numeric rows and untouched outer tests under the
original Brier+net criterion; no feature verdict transfers.

### Gemini Decision 2 exploratory fallback

Trigger only after: final data failure, invalid/collapsed calibrated scores (constant or
nonpositive Platt slope), unrecoverable technical failure after one corrected retry within
cap, resource cap, coverage collapse, or failed veto verdict. Fix an invalid shared harness
first. Official references checked 2026-12-25:
`https://aistudio.google.com/docs/decisions-api` and
`https://blog.google/innovation-and-ai/models-and-research/gemini-models/gemini-decision-2/`
(about $0.10/M input, free output). No standard key is assumed present. Verify an authorized
account, quota and privacy-compatible data terms, then make one synthetic
`client.decisions.create` choice call. No new spend; only approved credits or free quota.
Use the same rendered state, exact outcome `QUESTION`, no labels, net BNB, IDs beyond public
pair, tools or extra context. Save model/version, vectors, hashes, token usage and p50/p95
latency. Evaluate raw floor plus train-tail Platt veto on identical rows against numeric
under the same rules; exploratory only. If the Laya fit gate alone fails, still benchmark
Gemini on the final frozen folds when all classes and viable numeric fit, calibration and
validation exist; if shared data are invalid, synthetic smoke only. Cap: 30M input tokens
($3 equivalent) and 3 hours; report incomplete if capped or insufficient; never relax the
gate or cherry-pick. If access cannot be verified, stop at numeric.

### Pre-look implementation clarifications (2026-12-25, after read-only review)

Recorded before any new look, scoring, training, upload or threshold search. No threshold,
split, schedule, model, metric or promotion rule above is changed; these points only settle
implementation readings found by the read-only audit.

- **Pair/time purges:** partitions are the trainable labels (`win`/`loss`/`unsellable`) from
  each original fold. `no_fill` and `unknown` rows are reported as exclusions before partition
  construction; they are never scored and do not enter fit/calibration/valid counts or
  pair/time purges. Every scored partition remains pair-disjoint and embargoed at both
  boundaries.
- **Laya diagnostic actions:** `zero_shot_floor` and `laya_alone` approval metrics are their
  own `p(win) >= 0.5` masks on eligible text rows, independent of numeric buys. They are
  diagnostic only, never runtime approvals and never the veto. `numeric_alone` and
  `numeric_with_laya_veto` remain unchanged; only the veto can promote, and only as a paper
  replay candidate.
- **Missing-text sensitivity:** "full-stream" covers all trainable validation rows, including
  missing-text rows, using the same numeric fit/calibration on eligible fit/calibration rows.
  `no_fill`/`unknown` stay excluded because they are not scored outcome labels. Missing-text
  numeric buys bypass Laya; Rust's current call to Laya when both fields are missing is
  reported as sensitivity, not as a promoted policy.
- **Run and score provenance:** dataset build requires `summary.json`, a clean worktree and
  one of the two frozen ranges (`2026-12-22` to `2027-01-12`, or to the count-only retry
  `2027-01-19`), and writes a run manifest with repository commit, dirty flag, the seven frozen
  config hashes, the five dataset file hashes and the `from_ms`/`to_ms` range. Compare copies and
  verifies that manifest (a dirty build or any range/hash mismatch rejects) and records its own
  repository commit/dirty state without changing the numeric report hash. Score metadata are
  mandatory for both `zero_shot` and `tuned`, all folds and scored roles; identities,
  numeric-report hash, JSONL/sidecar/score/checkpoint hashes, `max_len`, device, dtype and zero
  CPU fallbacks must be valid and consistent, tuned metadata must carry `fit_sha256` matching
  the verified fit corpus, and a tuned checkpoint must differ from the zero-shot base. Missing
  metadata, missing/extra/duplicate rows or invalid probabilities are harness errors.
- **Failure classes and fallback:** malformed inputs, missing hashes/metadata or invalid
  probabilities are shared-harness errors, never Gemini triggers, and must be fixed first.
  Valid-format collapsed scores (constant scores or a non-positive/non-finite Platt slope),
  resource-cap/technical failure after the one corrected retry, final gate failure after the
  allowed schedule, or a failed veto verdict are the only fallback triggers.
- **Order and artifact safety:** gate and numeric baseline must pass before Laya length
  planning, dry-run, scoring or upload; numeric reports use the explicit decision
  `numeric passed, scores pending`. Numeric and compare reports are written atomically and
  never overwrite an existing artifact. Kaggle privacy is verified on harmless placeholders
  before uploading real fit JSONL or pushing the training kernel; only one T4 is exposed to the
  process even if the Kaggle T4 x2 machine advertises two.

### Safety and no-go

No training, upload, new look or threshold search on 2026-12-25. Never touch collectors,
recorders, live services, `/mnt/dados`, sealed day-trade 2024-2025, retired 2022-2023 data
or real funds. Laya/Gemini remain offline evaluation candidates; they never approve trades
or widen risk in the Rust bot.
