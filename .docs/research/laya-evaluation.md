# Laya evaluation

Status: **not measured: insufficient data** (2026-11-29). The `laya-advisor-port` slice waits for this verdict.

## Why it could not run yet

The plan's gate says that with fewer than 5,000 training items the slice records "insufficient data" and stops before training.

| Input | Needed | Available on 2026-11-29 |
|---|---|---|
| Labelled items with a meaningful class (`win`, `loss`, `unsellable`) | ≥ 5,000 training items | 1,116 in total (287 / 174 / 655); 849 in the largest training fold |
| Token name and symbol (the text Laya reads) | One per decision point | None: the `token_snapshots` table is empty |
| Folds | The `labels-and-splits` folds | 3 folds on dataset `680ed16a…ae9d` |

`no_fill` rows (11,918) are not counted. They mean nothing could be bought at that tick, and that is not something text can predict.

Token snapshots are written only within `snapshot_max_lag_s` of their slot. This keeps them point-in-time, so the backfilled days have none. Snapshots start once the collector reaches the chain head.

## When to rerun

Rerun when a dataset built from collected data with snapshots has at least 5,000 `win`/`loss`/`unsellable` items in its training folds. At about 1,100 such items per dense day, that is roughly one week of collection.

Steps, in order:

1. Build the `laya-train` JSONL from that dataset. Name and symbol go in as untrusted text.
2. Measure zero-shot `english` as the floor.
3. Run `laya-train --dry-run`.
4. Fine-tune.
5. Compare Laya alone, the numeric model alone, and the numeric model with Laya's score as a feature, on the same folds.

## Not measured

- **Zero-shot floor**: not measured, because there is no text.
- **Fine-tuning and dry run**: not run.
- **Three-variant comparison**: not run.
- **Promotion decision**: none yet.
