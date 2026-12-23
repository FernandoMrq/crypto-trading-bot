# Slice `real-check`: report (2026-12-23)

Nothing committed. No service installed, started or stopped by me. Units are written but will not
be installed now (new-coin robot paused).

## Result first

- **15 approved orders in the trial, 15 checked, none `unavailable`.** 14 had the same outcome as
  the simulated fill, 1 did not: a sell the simulation filled was `rugged` for real.
- **Closed and failed orders: simulated +0.017518 BNB, real +0.008587 BNB.** The whole gap is that
  one pool: without it, simulated +0.015269 and real +0.019119 (the real gas is lower).
- **One position is still "held" in both, but its pool was emptied.** Counting it as a total loss
  (-0.010182), the real result of the trial is **about -0.0016 BNB**.
- 15 orders in 54 minutes say nothing about profitability.

## Changes by file

| File | Change |
|---|---|
| `crates/exec/src/paper.rs` | `Observed::on_event` times the inner `strategy.on_event` call and records one `timing` line per intent, before the decision lines. Nothing reads the number. |
| `crates/exec/src/audit.rs` | `timing` in the module doc; `side_name` shared with the intent JSON. |
| `crates/exec/tests/paper.rs` | `each_order_has_the_strategys_thinking_time_before_its_decision` (failed first: 0 lines, 4 expected). |
| `crates/collect/src/token_snapshot.rs` | Existing quote, round-trip and delayed-sell steps made `pub` and split into request builders and decoders that `real-check` reuses. Behaviour unchanged (its tests pass). |
| `crates/bot/src/real_check.rs` (new) | `cryptobot real-check --run-dir <dir> [--rpc-config] [--config-dir]`. |
| `crates/bot/tests/real_check.rs` (new) | Two tests against a local fake JSON-RPC server. |
| `crates/bot/src/main.rs` | The subcommand. |
| `deploy/cryptobot-paper-real.service` (new) | Second paper run, `--lag-secs 20 --poll-secs 1`, in `~/.local/share/cryptobot/paper-real`. |
| `.docs/ops/runbook.md` | Section "Real check". |

Outside the slice's file list:

- `crates/bot/Cargo.toml`: tokio features `sync` and `time`, needed by the new command.
- `deploy/cryptobot-real-check.service`: the check is its own process, so its own unit.

## Settlement rule

For each approved `decision` line written after the command started:

1. Quote on a state node (timed: `quote_ms`).
2. Wait for the head two blocks after the replies arrived.
3. Simulate the order at that head (timed: `simulate_ms`).

- **Buy:** real spend and the `min_receive` of the fresh quote; router calldata and simulated swap
  through `eth_simulateV1`.
- **Sell:** amount is what the checked buys delivered. Output comes from the real reserves with that
  amount and the sell tax and success of a simulated round trip with the delayed sell (so cooldown
  tokens are not reported as unsellable). No storage slot is guessed.
- **Measured:** delay, node response times (HTTP only, pacing wait is only in `delay_ms`), reserves,
  tax, whether the sell works, swap gas units.
- **Assumed:** inclusion two blocks after the reply, nobody reacts to our order, no front-running,
  gas price and approve gas from `sim.toml`.
- **A sell misses:** rules tied to the address, block or amount (the fake account does not hold the
  token), and the reserves do not include our own buy.

## File formats

### `timing` line in `audit.jsonl`

```json
{"cursor":{"available_at_ms":1798054332000,"seq":18446744073709551615},"kind":"timing","mode":"paper","pair":"0xe94b58000e99233f5d415f40a2a4d798d11ac6d2","side":"buy","think_us":396}
```

### `<run-dir>/real.jsonl`, one line per order

```
{"kind":"real_order","side":"buy|sell","pair":"0x…","token":"0x…",
 "decision":{"available_at_ms":N,"seq":N},"seen_ms":N,"done_ms":N,"delay_ms":N,
 "quote_ms":N|null,"simulate_ms":N|null,"block":N|null,
 "outcome":"filled|failed_slippage|expired|unsellable|rugged|unavailable",
 "amount_in":"…","amount_out":"…","gas_wei":"…","tax_bps":N|null,"detail":null|"…"}
```

Deviation from the plan: `quote_ms`, `simulate_ms` and `block` are `null` when not measured.

Real sell line:

```json
{"kind":"real_order","side":"sell","pair":"0xe94b58000e99233f5d415f40a2a4d798d11ac6d2","token":"0xce7f0f7c0f422cd4c0747124a6a70995a9fc7777","decision":{"available_at_ms":1798054449000,"seq":18446744073709551615},"seen_ms":1798054469840,"done_ms":1798054472100,"delay_ms":23100,"quote_ms":145,"simulate_ms":286,"block":141081531,"outcome":"filled","amount_in":"115003021524367905009722","amount_out":"17785858053576554","gas_wei":"112159000000000","tax_bps":0,"detail":null}
```

Real `rugged` line:

```json
{"kind":"real_order","side":"sell","pair":"0x58950f7a2f2fde2374385e97bbec7e8a07d9eb24","token":"0x22b115cd30f047b1afc6dc5ec49e602d1fb77777","decision":{"available_at_ms":1798056486000,"seq":18446744073709551615},"seen_ms":1798056506631,"done_ms":1798056508408,"delay_ms":22408,"quote_ms":154,"simulate_ms":null,"block":141086056,"outcome":"rugged","amount_in":"111561002901503629421332","amount_out":"0","gas_wei":"350000000000000","tax_bps":null,"detail":"47611218405167 wei of quote left in the pool"}
```

The committed app (`crates/app/src/audit.rs`, `read_real` and `thought`) reads the same field names
and types for both formats. I compared them by reading the code; I did not run the app on these files.

### Unit files

Full text in `deploy/`. The command lines:

```
ExecStart=%h/.local/share/cryptobot/paper-real/cryptobot paper --strategy model_signal --model-dir %h/.local/share/cryptobot/models/2dc19c2f79b9-fold_3 --config-dir %h/.local/share/cryptobot/paper-config --data-dir %h/.local/share/cryptobot --out %h/.local/share/cryptobot/paper-real --lag-secs 20 --poll-secs 1
ExecStart=%h/.local/share/cryptobot/paper-real/cryptobot real-check --run-dir %h/.local/share/cryptobot/paper-real --rpc-config %h/.local/share/cryptobot/rpc.toml --config-dir %h/.local/share/cryptobot/paper-config
```

`systemd-analyze --user verify` complained only that the binary is not there (not installed).

## The lag

Store data, 23 h up to the trial. Lost rows are never delivered later.

| lag | pair events lost | pairs lost | 1m bars lost | decision to end of check, median / worst | margin before 30 s |
|---|---|---|---|---|---|
| 10 s | 6.2% | 6.0% | 91% | 12.4 / 13.6 s | 16.4 s |
| 15 s | 4.7% | 4.7% | 85% | 17.4 / 18.6 s | 11.4 s |
| **20 s** | 3.6% | 3.7% | 75% | 22.4 / 23.6 s | 6.4 s |
| 25 s | 2.7% | 2.8% | 66% | 27.4 / 28.6 s | 1.4 s |

20 s is the largest lag that left at least 5 s before the expiry. Times are the lag plus the check
overhead of the 15 trial orders (min 1.66, median 2.41, max 3.59 s).

Smallest lag that would have delivered **every** row (part file write time against `available_at`):

| table | smallest lag | p50 | p99 |
|---|---|---|---|
| 1m klines | 168.9 s | 32.9 s | 61.9 s |
| pair_events | 147.4 s | 2.8 s | 46.5 s |
| pairs | 145.4 s | 2.9 s | 52.7 s |
| token_snapshots | 12.5 s | | |

Gap rows are written before their `available_at`. 1s klines go up to 1050 s (archives; the model
features do not read them). At the current run's lag of 90 s, 0.1 to 0.3% of rows are still lost.

### Market features and decisions

Share of minutes with all six market features missing: lag 10 92%, 15 88%, 20 77%, 25 67%, 90 1%.
The model scores them as missing, it does not refuse.

In the trial, against the current run (lag 90, computed offline with the `core::features::market`
rule, not logged by the bot):

| | trial (lag 20) | current (lag 90) |
|---|---|---|
| buy decisions | 9 | 9 |
| same pair in both | 7 | 7 |
| some market feature missing | 9/9 | 5/9 |
| all six missing | 8/9 | 1/9 |

So the second run **can decide differently**, not only fill differently. Probabilities differ on
`58950f7a` (0.786 vs 0.789), `e94b58` (0.972 vs 1.000) and `d3648ae7` (0.786 vs 0.828). The current
run was restarted during the trial, so part of its decisions were replayed with all rows.

## Trial

19:28:50 to 20:22:58 UTC (54 min, not the planned hour: closed early on the change of plan). Scratch
paper run in `.tmp/orca-p5/trial/run` (lag 20, poll 1, real data dir read-only), `real-check` with the
installed `rpc.toml` and `paper-config`. Real nodes, read-only requests.

### Every order, simulated against real

| # | UTC | side | pair | simulated | real | simulated amount | real amount | real vs simulated | gas sim/real (BNB) | seen s | done s | quote/sim ms | blocks after decision | think us |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 1 | 19:32:12 | buy | `0xe94b5800` | filled | filled | 109,613 tokens | 115,003 tokens | +4.92% | 0.000360 / 0.000182 | 20.57 | 21.98 | 137/163 | 48 | 396 |
| 2 | 19:34:09 | sell | `0xe94b5800` | filled | filled | 0.016553 BNB | 0.017786 BNB | +7.45% | 0.000350 / 0.000112 | 20.84 | 23.10 | 145/286 | 48 | 20 |
| 3 | 19:37:48 | buy | `0x58950f7a` | filled | filled | 108,759 tokens | 111,561 tokens | +2.58% | 0.000360 / 0.000182 | 20.25 | 21.66 | 153/157 | 49 | 653 |
| 4 | 19:42:36 | buy | `0xf3bc456e` | failed_slippage | failed_slippage | 0 tokens | 0 tokens | - | 0.000300 / 0.000122 | 21.31 | 22.71 | 197/154 | 50 | 388 |
| 5 | 19:49:09 | buy | `0x1682ac32` | filled | filled | 154,685 tokens | 142,359 tokens | -7.97% | 0.000360 / 0.000182 | 21.39 | 23.16 | 159/137 | 51 | 721 |
| 6 | 19:52:48 | sell | `0x1682ac32` | filled | filled | 0.015403 BNB | 0.014625 BNB | -5.05% | 0.000350 / 0.000112 | 20.39 | 22.30 | 149/280 | 49 | 32 |
| 7 | 19:52:54 | buy | `0x9aa90f1a` | failed_slippage | failed_slippage | 0 tokens | 0 tokens | - | 0.000300 / 0.000122 | 21.27 | 22.68 | 144/153 | 50 | 865 |
| 8 | 19:56:36 | buy | `0x654bbe36` | filled | filled | 66,895 tokens | 68,565 tokens | +2.50% | 0.000360 / 0.000185 | 20.96 | 22.35 | 139/160 | 49 | 357 |
| 9 | 19:59:09 | sell | `0x654bbe36` | filled | filled | 0.006815 BNB | 0.006890 BNB | +1.09% | 0.000350 / 0.000115 | 20.86 | 23.14 | 142/299 | 50 | 734 |
| 10 | 20:00:00 | buy | `0xd3648ae7` | filled | filled | 116,456 tokens | 120,101 tokens | +3.13% | 0.000360 / 0.000182 | 20.86 | 22.27 | 153/148 | 50 | 415 |
| 11 | 20:08:06 | sell | `0x58950f7a` | filled | **rugged** | 0.012959 BNB | 0 BNB | - | 0.000350 / 0.000350 | 20.63 | 22.41 | 154/- | 51 | 593 |
| 12 | 20:11:21 | buy | `0x2b174499` | filled | filled | 130,387 tokens | 127,629 tokens | -2.12% | 0.000360 / 0.000182 | 21.79 | 23.59 | 161/139 | 52 | 401 |
| 13 | 20:14:54 | buy | `0xa1c7cffb` | filled | filled | 99,037 tokens | 106,769 tokens | +7.81% | 0.000360 / 0.000182 | 20.56 | 21.95 | 170/150 | 48 | 416 |
| 14 | 20:16:48 | sell | `0x2b174499` | filled | filled | 0.015473 BNB | 0.015179 BNB | -1.90% | 0.000350 / 0.000112 | 20.29 | 22.16 | 145/307 | 48 | 476 |
| 15 | 20:22:09 | sell | `0xa1c7cffb` | filled | filled | 0.015175 BNB | 0.016358 BNB | +7.80% | 0.000350 / 0.000112 | 20.63 | 22.55 | 159/310 | 49 | 61 |

"seen" and "done" are seconds after the decision. The simulated fill assumes 40 blocks (18 s); the
real check settled 48 to 52 blocks after the decision. `quote_ms` median 153, `simulate_ms` median
160, `think_us` median 415.

### Per pair (BNB: spent / received / gas / result)

| pair | simulated | real |
|---|---|---|
| `0xe94b5800` | 0.010000 / 0.016553 / 0.000710 / **+0.005843** | 0.010000 / 0.017786 / 0.000294 / **+0.007492** |
| `0x58950f7a` | 0.010000 / 0.012959 / 0.000710 / **+0.002249** | 0.010000 / 0.000000 / 0.000532 / **-0.010532** |
| `0xf3bc456e` | 0 / 0 / 0.000300 / **-0.000300** | 0 / 0 / 0.000122 / **-0.000122** |
| `0x1682ac32` | 0.010000 / 0.015403 / 0.000710 / **+0.004693** | 0.010000 / 0.014625 / 0.000294 / **+0.004332** |
| `0x9aa90f1a` | 0 / 0 / 0.000300 / **-0.000300** | 0 / 0 / 0.000122 / **-0.000122** |
| `0x654bbe36` | 0.010000 / 0.006815 / 0.000710 / **-0.003895** | 0.010000 / 0.006890 / 0.000300 / **-0.003410** |
| `0xd3648ae7` | 0.010000 / still held / 0.000360 / open | 0.010000 / still held / 0.000182 / open |
| `0x2b174499` | 0.010000 / 0.015473 / 0.000710 / **+0.004763** | 0.010000 / 0.015179 / 0.000294 / **+0.004885** |
| `0xa1c7cffb` | 0.010000 / 0.015175 / 0.000710 / **+0.004465** | 0.010000 / 0.016358 / 0.000294 / **+0.006065** |
| closed and failed | **+0.017518** | **+0.008587** |

### The two emptied pools

- `58950f7a` was drained at block 141083128 (19:46:29 UTC), `d3648ae7` at block 141086043
  (20:08:21 UTC). Both rows were stored 32 s after `available_at`, so the lag-20 run **never saw
  them**: it "sold" the first at a profit and still holds the second.
- The current run (lag 90) marked both as rugged (`exit:liquidity_drop`). For the first one it was
  still catching up after a restart, so it had all rows.
- This is the price of the short lag, and it argues against reading the second run's paper numbers
  without `real.jsonl`.

### Smoke test before the trial

Three hand-made buys and sells on live tokens (not paper orders): all answered on the first try,
2.9 to 4.4 s each. One sell came out `rugged`; a direct `getReserves` confirmed the pool was empty.

## Cost and effect on the collector

- Trial paper run (poll 1): 7 min 44 s CPU in 54 min (about 14% of one core), about 1.0 GB RSS.
  `real-check`: 2 s CPU, 8.5 MB RSS.
- **Rate limit:** `real-check` keeps each endpoint's `min_interval_ms` for its own requests only. It
  does not see the collector's requests, so the two together can pass the interval for an instant.
  Its volume is a few requests per order plus one keep-warm every 15 s; requests were not counted.

Collector write delay of `pair_events`:

| window | p50 | p99 | max | rows over 20 s |
|---|---|---|---|---|
| hour before the trial | 2.6 s | 24.3 s | 37.0 s | 1.9% |
| during the trial | 3.0 s | 128.7 s | 150.4 s | **11.6%** |

- **The collector was slower during the trial window. I cannot attribute it to my processes or rule
  them out.** The first 12 minutes matched the hour before; the spikes came after. In the same
  window, not mine: a collector restart (19:44:45 UTC), a paper restart with full replay, app preview
  restarts, another project's restart, other builds, and drpc rate limits (6 times).
- After the trial: 20:20 UTC bin 0% over 20 s (worst 8.9 s); 20:25 bin, which includes my workspace
  checks, 5.5% (worst 26.4 s); 20:28 window 2.9% (worst 22.3 s, 770 rows).
- Worth one repeat of the comparison before any second run is installed.

## Acceptance criteria

| Criterion | Evidence |
|---|---|
| `timing` line before each decision; `paper-compare` ignores it | New test; `paper_session_compares_with_a_replay_of_its_span` passes. |
| Follows `audit.jsonl`, approved orders, quote then simulate two blocks later, no key, no send | `each_approved_order_gets_what_the_chain_would_have_given` asserts only `eth_blockNumber`, `eth_call`, `eth_simulateV1` and block >= first head after the quote + 2. |
| Buy uses real spend and `min_receive`; sell uses the checked amount, reserves, tax | Same test; mutations (reserves not oriented, `min_receive` not applied) each failed a test. |
| `real.jsonl` format | Above. |
| Failing node or sell without a filled buy gives `unavailable` | Tests. |
| Restart repeats no order and checks no older one | `a_restart_repeats_nothing_and_still_knows_what_the_checked_buys_hold`. |
| Shares endpoints under minimum intervals | Per process only, see "Rate limit". |
| Unit file for a short-lag run outside `paper/`, lag measured | Written, **not installed**. |
| One-hour trial on real nodes, collector delay compared | 54 min, 15 orders; collector result above. |

The `real_check` tests were written before the code but first ran after it, so their sensitivity was
checked by mutation. The two-block wait mutation passed at first; the restart test was strengthened
until it failed.

## Checks

Run after the trial, on the tree with the app commit:

- `cargo fmt --all --check`: clean.
- `cargo clippy --workspace --all-targets -- -D warnings`, and with `--features cryptobot/live`: no
  warnings.
- `cargo test --workspace`: 487 passed, 0 failed, 3 ignored.
- `cargo test --workspace --features live`: 494 passed, 0 failed, 3 ignored.
- After these I changed one number in a comment of `deploy/cryptobot-paper-real.service`.

The first workspace run failed on unresolved `collect::token_snapshot` names: a stale `collect` build
artifact in `target/`. I touched the `.rs` files outside `crates/app` (mtime only) and ran
`cargo clean -p app --profile dev` (6.8 GiB of app dev artifacts, rebuilt by the next run).

## Not done or not checked

- **`security-auditor` gate not run** (no subagents allowed). Self-review only: read-only methods
  asserted by test, no key and no `live` dependency, addresses validated, amounts parsed as `u128`,
  node text capped, gas capped, decoders bounds-checked.
- HTTP response body size is not capped (shared `ReqwestHttp` adapter); only the 10 s timeout bounds it.
- **Day-trade orders are not checked.** `real-check` handles on-chain pool orders; `kline:` intents
  are skipped silently. The day-trade robot needs its own check.
- Python research tests not run (no research Python changed).
- A restart of the second paper run forgets its open positions (no `--from`).
- A buy that failed on paper and filled for real stays held in `real.jsonl`.
- The `min_receive` of a sell is scaled from the buy's: a judgement call, not measured.
- Scratch files stay in `.tmp/orca-p5/` (git-ignored).

## State left

`cryptobot-collect` active, `cryptobot-paper` inactive (stopped by the coordinator's change of plan,
not by me). My trial processes are stopped; the collector is the only `cryptobot` process.

## Security review (2026-12-23, after the trial)

Verdict: safe to commit; static review, no tests run by the reviewer. `Nice=10` and `MemoryMax=256M`
were added to `cryptobot-real-check.service`. Before enabling the two units:

- Measure the collector delay again, before and during a run, on a quiet machine.
- Clear the checked holdings at each `run_start`, or a pair bought again after a restart is reported with the wrong amounts.

Also open, already present in the collector: node reply size has no limit, and a syntax error in
`rpc.toml` can print the offending line, with any token in it, to the journal (`bsc_pairs.rs:112`).
