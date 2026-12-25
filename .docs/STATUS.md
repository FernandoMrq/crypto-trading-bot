---
state: em andamento
next_step: "Wait for the 24 h futures recorder measurement in /mnt/dados/cryptobot/futures (~2026-12-25 11:15 -03), review size/gaps, then fix retention; decide Laya gate scope/readiness gaps G1-G5 before rerun (4,873/5,000 text items on 2026-12-25, 127 short); follow Tendência do Bitcoin in paper ('in test', installed and running); pending app backlog: simulate-view, config-editor, retrain-pipeline, training-view, install-app"
blocker: "Laya not promoted: gate 4,873/5,000 trainable items with text on 2026-12-25 (127 short; training-fold text 4/899/2,243); no Laya predictor/compare command and readiness gaps G1-G5 open (512-token truncation, per-fold gate, missing-text rows kept, feature-vs-veto rule, /v1/systemone route); full fine-tune does not fit 6 GB GPU"
updated: 2026-12-24
verify: "cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo test --workspace --features live"
owner_repo: ""
---

# Status

## Current focus

Rust rewrite of the BSC/PancakeSwap new-pair bot. The .NET solution was removed.
`2026-12-21-strategy-study-laya-and-collector-unblock.plan.md` is done: the collector
is unblocked, flow/buyer features and the dataset text sidecar are shipped, and the
Laya and strategy evaluations are recorded. Four plans run in order:

1. `done/2026-11-28-rust-foundation-and-market-data.plan.md` — workspace and local data (done; collector runs as `cryptobot-collect.service`)
2. `done/2026-11-28-faithful-replay-and-baselines.plan.md` — no-lookahead replay and baselines (done)
3. `done/2026-12-21-strategy-study-laya-and-collector-unblock.plan.md` — collector quorum/delayed-sell fix, flow features, text sidecar, Laya/strategy evaluation (done; awaiting Rust-port decision)
4. `2026-11-28-paper-and-live-execution.plan.md` — paper trading, wallet, gated live trading (pending)

**Desktop app (2026-12-23):** `cryptobot-app` (`cargo run --release -p app`, in Portuguese) shows
health, the current paper run with its trades and price charts, pauses and resumes buys, starts,
stops and restarts `cryptobot-paper`, restarts the collector, and lists why real money is locked.
It cannot sign, trade or enable live. Operation: `ops/runbook.md`. On 2026-12-24 it gained the
**Trabalhos** screen (`crates/app/src/jobs.rs`): it starts a typed last-day `filtered_new_pair`
replay as a transient systemd user service (`Nice=10`, `MemoryMax=2G`) that survives closing the
window, shows progress/log tail, cancels the whole cgroup after confirmation, and refuses with
under 40 GB free or another heavy job running. `cargo test -p app`: 120 passed, 1 ignored; clippy
clean.

**Several robots and the candle robot (2026-12-23):** the first screen is **Robôs**, with one card
per robot (Moedas novas, Tendência do Bitcoin, Todas as estratégias, Day trade) and a switch and
file-based pause/reset for the candle robots. `cryptobot-robot@trend.service` is installed and
running on paper money with 1,000 USDT; it follows the daily BTC trend rule and is marked
"Em teste"/"Sem vantagem comprovada". The new-coin run stays paused and
`cryptobot-paper.service` is inactive. Todas as estratégias and Day trade have no runtime: the
daily learner did not beat its control; the 30-futures 8-hour learner lost 13.75 bps per trade
after costs (`.docs/research/daytrade-futures-ml-results.md`), a pre-registered six-variant
optimization round (small/depth-2 trees, ranking objective, regime and tier mixture of experts,
top-one) also failed all marks, a fee-checked confidence-filter round (actual taker fee
5 bps/side + 1 bp slippage) also failed all marks, and the final pre-registered portfolio-aware
hold test (look 11) also failed:
`rank_objective` net +1.02 bps/slot at 6 bps/side, 99.55% interval [-6.55, +8.41], 2023 negative
(-0.51 bps/slot, -10.82%), stress -4.73 bps/slot, worst drawdown -49.19%
(`.docs/research/daytrade-experts-results.md`,
`.docs/research/daytrade-round2-results.md`, `.docs/research/daytrade-hold-results.md`). Per the
protocol the day-trade line retires and day trade stays off; no more tuning on 2022-2023 and no
order-book recorder is started from this branch. The period 2024-01 to 2025-05 remains sealed.

**New intraday line (2026-12-24):** the user confirmed the intraday work stays in this project.
A new forward public-data recorder (`research/futures_recorder.py`, protocol
`.docs/research/daytrade-data.md`, config `config/futures-recorder.toml`, user unit
`cryptobot-futures-record.service`) is recording 8 liquid USD-M coin perpetuals (`BTCUSDT`,
`ETHUSDT`, `ZECUSDT`, `SOLUSDT`, `XRPUSDT`, `DOGEUSDT`, `NEARUSDT`, `BNBUSDT`) to
`/mnt/dados/cryptobot/futures`: top-10 book snapshots every 100 ms, aggregated trades, mark
price/funding every 1 s and liquidations filtered to the universe, compressed with zstd into
hourly files with local receive-ms prefix. It is a single 24 h size/gap measurement
(`--duration-sec 86400`) with a 50 GB free-space guard; status is in
`/mnt/dados/cryptobot/futures/status.json`. No new model, no retention set and no sealed data;
REST open-interest/long-short polling waits for this measurement review. On 2026-12-24 the
read-only reader/integrity tool `research/futures_reader.py` and causal order-flow features
`research/futures_features.py` (28 columns, 10 tests) landed. A partial ~7.1 h read found
238,741,213 compressed bytes / 1.78 GB uncompressed / 5.6 M records, a linear projection of
~805 MB/day compressed (~6.0 GB/day uncompressed), mean receive latency ~142 ms (p95 ~146 ms),
0 bad lines/frames and 32 live open tail frames. Depth payloads are full top-10 replacement
snapshots despite the `depthUpdate` name; `aggTrade.m=False` is a taker buy. Venue check:
`.docs/research/venue-eligibility.md` records that Binance Brazil/Bybit/OKX restrict derivatives
for Brazilian residents, Hyperliquid is not restricted in its terms but is unlicensed and
non-custodial, and B3 BIT futures are a regulated domestic fallback; written venue confirmation
and Brazilian legal/tax counsel are required before any real money.

**Laya (2026-12-25):** a fresh dataset built read-only from the live store
(`d127a3521f282fd021518e922a1da17c9b23c1eb2d71879d872303ad3ba5ccc7`, 2026-12-19T00:00Z to
2026-12-25T02:00Z; 230,093 rows, 8,317 trainable) reached **4,873 of 5,000** trainable items with
sanitized text (127 short; win 1,006, loss 267, unsellable 3,600), so the gate remains
`insufficient data` and no zero-shot, dry-run or fine-tune was started. Timely snapshots now cover
about 99% of new trainable items (1,500-1,900 text items/day), so the total should pass within
hours; training-fold text is still sparse (fold 1/2/3 train 4/899/2,243). The readiness audit
`.docs/research/laya-readiness.md` found the gate, JSONL builder and `laya-train --dry-run` work
but there is no predictor/compare command and five gaps need decisions before a rerun: 512-token
truncation with 42 features (G1), total-vs-training-fold gate (G2), JSONL keeps rows without text
(G3), rule tests a feature while the bot uses a veto (G4), and port 8000 has no `/v1/systemone`
route (G5). Full fine-tune does not fit the 6 GB GPU (Kaggle upload needs approval); zero-shot
does. The gate worker's `/tmp/opencode/laya-eval` dataset (147 MB, tmpfs) is ephemeral.

## Latest verdicts (2026-12-21)

| Area | Result |
|---|---|
| Collector | `cryptobot-collect` is active on the P1 binary (`e6d5c5b9…`); quorum, deep endpoints and delayed-sell snapshots are live, and `bsc-logs` cursor advanced to `140695655` with no canary/range-fail loop. |
| Data readiness | Dataset `22a347e6eb175c9dfd5b7a71815f954769bb002fd1674329154cf9968cb5d0e0`: 100,331 rows, 3,211 trainable items; snapshot-only features 99.6% missing; only 3 of 2,186 trainable validation rows have complete snapshot coverage. |
| Laya | **`insufficient data`**: gate counts 6 of 5,000 trainable items with sanitized text (2 win / 1 loss / 3 unsellable); no dry-run, fine-tune or variant comparison was run. |
| Strategy | **`insufficient data`** overall: H1 survival screen `insufficient data` (sparse snapshots); H2/H3 flow/buyer `not supported` (0 of 3 folds beat baseline on Brier, EV and realized net). Offline evidence only; locked holdout untouched. |
| Rust port | In progress after operator approval: `model_signal` runs in `paper`/`paper-compare` with model id in status/audit; bounded Laya advisor core (state parity, cache, timeout, veto-only) and local HTTP `/v1/systemone` backend with CLI flags are landed; in-process `laya-rust`/ONNX and checkpoint wiring wait for a promoted checkpoint. |

## Scenario evaluations (2026-12-22)

Offline simulation only; locked holdout untouched, no fork or live test.

| Area | Result |
|---|---|
| New coins (`model_signal` retrained, 29 days) | **`not established`**: out of sample +1.16 mBNB per 10 mBNB buy [+0.78, +1.53] over 1,456 attempts, but it fails the cost rule (20-block latency, 5% extra slippage, 20% tax), and 1,438 of the 1,456 bought pairs lose over 80% of liquidity within an hour. Details: `research/newcoins-scenarios.md`. |
| Day trade (60-minute model, Binance pairs) | **no edge**: -28.6 bps per trade [-41.0, -14.5] over 601 trades. Details: `research/daytrade-scenarios.md`. |
| Day by day (new model each day, 2026-12-01 to 12-21, 40-block delay, risk engine on) | **positive in simulation**: +1.93 mBNB per 10 mBNB buy [+1.41, +2.57] over 327 buys, 15 days up, 1 down, 5 without a trade. Same days as the study above, so not independent evidence. Details: `research/daily-walkforward.md`. |

**Forward paper run (started 2026-12-22, service `cryptobot-paper`):** `model_signal` on data after
its dataset, simulated fills, 40-block latency instead of 4. Reason: pair events reach the store
14.4 s after the block at the median (25 s at p75, 132 s at p90; 160,947 rows over 3 h, catch-ups
included), about 32 blocks, and the study's edge was already not distinguishable from zero at 20.
Review suspended: the user paused this run on 2026-12-23. Operation: `ops/runbook.md`.

**Data delay cut on 2026-12-22 at 17:01 (-03:00), in the middle of that run.** Same script before
(2.5 h) and after (1.8 h):

| Measure | Before | After |
|---|---|---|
| Pair event delay, median / p90 | 15.4 s / 107.8 s | 3.5 s / 5.1 s |
| Writes more than 60 s apart | 13 | 0 |
| 1m candle delay, median | 637 s | 18 s |
| Token snapshots dropped | 57% | 0% |
| Snapshots with `sellable=unknown` | 83% | 85% (cause still unknown) |
| Rate-limit warnings per hour | 4.7 (24 h) | 7 |

The restarted paper run repeated all 79 earlier decisions exactly. `latency_blocks` stays at 40
until the review. More snapshots now arrive, so the share of buys with a known tax can change from
this date: compare the days before and after it separately.

## Open cards

| Card | Role | State | Since |
|---|---|---|---|
