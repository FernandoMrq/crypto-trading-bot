# Collector canary quorum and the startup CPU hang

Status: **implemented and tested locally (2026-12-21); live deploy validation is the next slice**.

## Problem

`eth_getLogs` on free BSC endpoints is validated with a always-active canary pair (WBNB/USDT V2).
A canary-empty answer was rejected as "range not served" and became a gap once the stall limit was
reached. BSC blocks are ~0.45 s, so a 20-block canary window can be genuinely quiet; the old rule
froze collection for hours at cursor `140.644.360` and could not distinguish a quiet canary from a
node that drops logs.

A previous WIP build with the quorum patch was deployed, then looked like a 100% CPU hang with no
new `bsc-logs` segments and had to be SIGKILLed after ~6 minutes. That blocked trusting the quorum
build, so the hang was diagnosed before landing the fix.

## Root cause of the reported CPU hang

The quorum patch was not the cause. Journal evidence from the live test:

- `cryptobot[3112030]` started `14:38:01`, probed all endpoints by `14:38:38`, got the head at
  `14:39:17`, logged state-endpoint capabilities at `14:39:18..36`, then logged nothing else.
- systemd killed it at `14:45:03`: `Consumed 5min 17.578s CPU time, 5.7G memory peak`.
- The restored old binary showed the same startup gap: capabilities finished at `14:46:44`, the
  first token snapshot appeared at `14:59:00` (~12 min), the first `bsc-logs` cycle at `15:01:58`
  (~15 min). It was healthy afterwards, so this was startup work, not a loop in the quorum code.

`token_snapshot::run_snapshots` scanned **every** `TokenSnapshot` row on startup to rebuild the
`last_taken` and creator maps. The production table held ~13 GB of Parquet across ~1.9 million
tiny part files (one part per snapshot), so the scan was a synchronous multi-minute CPU/IO loop
inside the `tokio::join!` future that also drives `collect_bsc_notify`. Until it finished, the
collector future was never polled again: high CPU, no `bsc-logs`, no snapshots.

### Fix

`run_snapshots` now reads only snapshot rows from the lag window (`snapshot_max_lag_s` plus a 60 s
margin) through `Store::scan_range`, and only pairs from the tracking window. Older snapshots
cannot change which slot is still due: the tracker skips slots older than the lag limit anyway.
Their creators are re-fetched once when the pair is next snapshotted (the creator call is already
part of the same batch). This turns a multi-minute full-table scan into a few date partitions and
unblocks the collector.

A deterministic regression test,
`startup_ignores_snapshot_partitions_older_than_the_lag_window`, puts a corrupt old Parquet part
in `tables/token_snapshots/2000-01-01/` and verifies `run_snapshots` starts without reading it.
The old full scan failed on that file.

## Canary quorum rule

`crates/collect/src/rpc_pool.rs`:

- A canary-empty range (`canary_min_blocks` or longer) is accepted only when another log endpoint
  run by a **different operator** returns the canonical-identical log set for the same range.
- Canonical comparison sorts logs and normalizes hex case/extra fields across every log
  field consumed downstream: `blockNumber`, `logIndex`, `blockTimestamp`,
  `transactionIndex`, `blockHash`, `transactionHash`, `address`, `topics`, `data` and
  `removed`. A reversed response from both sides still confirms; a peer differing in a
  timestamp or transaction index does not.
- Operator grouping uses the last two host labels (`rpc-bsc.48.club` and `0.48.club` are both
  `48.club`; IP hosts are distinct per address). Same-operator endpoints never confirm each other.
- A peer that is unavailable, cooling down, over its range limit, undecodable, or returns a
  different log set leaves the range rejected; it fails over to the next endpoint or becomes a
  gap, never an empty range. A disagreement rejects the range immediately instead of shopping for
  an agreeing peer.
- An accepted quorum request records the confirming URL in `Request.confirmed_by`. The field is
  `Option<String>` with serde default/skip-if-none, so raw segments written before this change still
  deserialize and normal requests stay byte-compatible.
- Normal canary-bearing answers, failover from a lying empty endpoint to a truthful peer, range
  splitting, resume, and re-probe behavior are unchanged.

## Endpoints and probe

`config/rpc.toml` adds two unauthenticated log endpoints:

- `https://1rpc.io/bnb` — measured max range 50 blocks, depth ~500,000 blocks.
- `https://bsc.api.pocket.network` — measured max range 500 blocks, depth ~3,000,000 blocks.

The probe range ladder is now `[1000, 500, 100, 50, 25, 10]` so the 50-block tier is usable by
the pool and probe. `bsc.blockrazor.xyz` and `bsc.drpc.org` remain listed; the probe excludes them
when they fail the topic-only canary check.

## Tests run

- `cargo test -p collect --lib`
- `cargo test -p collect --test bsc_pairs`
- `cargo test -p collect --test token_snapshot`
- Full flow before the phase commit:
  `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings &&
  cargo test --workspace && cargo test --workspace --features live`.

New tests cover quorum acceptance, reversed peer order, lying empty endpoint failover,
unconfirmed gaps, conflicting answers, same-operator exclusion, 50-block probe tier, config
endpoints, `Request.confirmed_by` backward compatibility, and the startup partition bound.

## Not yet verified

The live runtime still runs the old binary/config until the `collector-deploy-validate` slice
performs the backed-up install and ≤180 s smoke (new probe table, cursor advancing beyond
`140.644.360`, no CPU spin, snapshots flowing, no repeated canary failure). Rollback restores
`~/.local/share/cryptobot/bin/cryptobot` and `rpc.toml` from
`~/.local/share/cryptobot/backups/2026-12-21-collector-fix/`.
