---
state: em andamento
next_step: "Gravação contínua de futuros ativa com retenção rotativa de 180 dias/teto de 150 GB + guard de 50 GB, vigiada a cada 5 min (alerta abaixo de 100 GB livres); H4 v2 congelado, corrigido e revisado, com primeiro gate agendado para 2027-01-12 02:00 UTC e retry condicional de contagem em 2027-01-19 02:00 UTC; seguir Tendência do Bitcoin em paper ('in test', instalado e rodando); backlog pendente do app: simulate-view, config-editor, retrain-pipeline, training-view, install-app"
blocker: "H4 v2 sem look novo antes de 2027-01-12; checkpoint Laya 0.6.0 privado baixado e verificado com forward real em GPU validado só em estado sintético, mas fine-tune/Kaggle e receita ao vivo ainda não testados; dinheiro real bloqueado por confirmação escrita de venue e parecer jurídico/tributário; fine-tune completo não cabe na GPU local de 6 GB"
updated: 2026-12-25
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

**New intraday line (2026-12-24; measured 2026-12-25):** the user confirmed the intraday work
stays in this project. The one-shot forward public-data recorder (`research/futures_recorder.py`,
protocol `.docs/research/daytrade-data.md`, config `config/futures-recorder.toml`, user unit
`cryptobot-futures-record.service`) recorded 8 liquid USD-M coin perpetuals (`BTCUSDT`,
`ETHUSDT`, `ZECUSDT`, `SOLUSDT`, `XRPUSDT`, `DOGEUSDT`, `NEARUSDT`, `BNBUSDT`) to
`/mnt/dados/cryptobot/futures`: top-10 book snapshots every 100 ms, aggregated trades, mark
price/funding every 1 s and liquidations filtered to the universe, compressed with zstd into
hourly files with local receive-ms prefix. The 24 h measurement (`--duration-sec 86400`, 50 GB
free-space guard) ended at **2026-12-25T14:15:10Z** with `Result=success`/exit 0. It wrote
**785 `.jsonl.zst` files + `status.json`** (648 MiB on
disk): **642.9 MiB compressed / 4.9 GiB uncompressed / 15,116,286 records** over 24.00 h
(14:15:06.447Z to 14:15:05.466Z), with **0 bad lines, incomplete/corrupt or unterminated
frames**. Receive latency: mean 142.6 ms, p50 139, p95 150, p99 208, max 1,631 ms. Per stream:
depth 6,206,569 rows / 421.7 MiB; agg_trades 8,212,768 / 194.2 MiB; mark_price 691,176 /
26.7 MiB; liquidations 5,773 / 341.9 KiB; 21,176 out-of-universe liquidations ignored,
`bad_json=0`. All dense streams have 25/25 hourly files per symbol; only sparse liquidation
hours are empty (185 files). Two brief reconnects on 2026-12-24 (public_depth 19:23:00–02Z,
market 19:29:00–02Z; one error each) caused no reported corruption or missing dense hour.
Linear projection: **674.2 MB/day compressed** (5.27 GB/day uncompressed). `/mnt/dados` has
323.9 GB free; with the 50 GB guard, ~273.9 GB headroom is ~406 days at this rate (480 days to
empty), so 180 days (~121 GB) + 150 GB cap keeps the current sample inside the free space.
Continuous recording was then authorized and started: `config/futures-recorder.toml` sets
`retention_days = 180.0`, `max_total_gb = 150.0` and `min_free_gb = 50.0`; the unit runs
without `--duration-sec` with `Restart=on-failure` and was installed/started at
**2026-12-25T15:33:40Z** (enabled, active/running). Retention prunes at startup and every
300 s: hourly files whose hour end is older than 180 days, then oldest-first until the total
is at most 150 GB; open hours and non-data files are never deleted, and `status.json` adds a
`retention` block. The hard 50 GB guard still stops the recorder cleanly; `Restart=on-failure`
does not auto-restart a clean guard stop. A new alert-only watcher
`research/futures_space_watch.py` runs via the enabled user timer
`cryptobot-futures-watch.timer` every 5 min: it reads `status.json` only and checks freshness
(<= 60 s), continuous mode, free space (warn below 100 GB), retention (180 d / 150 GB) and
message age (<= 120 s), alerting through journal/log/desktop with a 30 min cooldown and always
exiting 0; state lives under `~/.local/state/cryptobot/`. The first check at 15:36:38Z was
healthy (323.9 GB free, both sockets connected, `bad_json=0`, 0 files pruned). Full research
tests 312 passed and Ruff clean. No new model or sealed data was touched. The read-only
`research/futures_reader.py` and causal features `research/futures_features.py` (28 columns, 10
tests) are in place; the earlier ~7.1 h partial projection (~805 MB/day) was superseded by this
full-day result. Depth payloads are full top-10 replacement snapshots despite the `depthUpdate`
name; `aggTrade.m=False` is a taker buy. Venue check: `.docs/research/venue-eligibility.md`
records that Binance Brazil/Bybit/OKX restrict derivatives for Brazilian residents,
Hyperliquid is not restricted in its terms but is unlicensed and non-custodial, and B3 BIT
futures are a regulated domestic fallback; written venue confirmation and Brazilian legal/tax
counsel are required before any real money.

**Laya (2026-12-25):** H4 v1 gate stayed `insufficient data`: the fresh read-only dataset
`d127a3521f282fd021518e922a1da17c9b23c1eb2d71879d872303ad3ba5ccc7` (2026-12-19T00:00Z to
2026-12-25T02:00Z; 230,093 rows, 8,317 trainable) reached 4,873 of 5,000 trainable items with
sanitized text (127 short; win 1,006, loss 267, unsellable 3,600; training-fold text
4/899/2,243), and no zero-shot, dry-run or fine-tune was started on it. GPT-6.3-Astra's binding
H4 v2 protocol is frozen in `.docs/research/laya-evaluation.md` (with pre-look clarifications):
range starts 2026-12-22T00:00Z; first exclusive end 2027-01-12T00:00Z at 02:00Z; only a count
failure allows the retry end 2027-01-19T00:00Z at 02:00Z, same start, then stop; cutoffs are
never moved for late execution or performance; durable private artifacts stay under
`/home/fernando/laya-eval/`. The original three walk-forward folds use fit/calibration/valid
thresholds and class checks after both 31-minute embargo and pair purges, numeric first, Laya
0.6.0 pinned at commit `55cf4c4...` with `max_len` 640 (768 only on pre-scoring overflow),
veto-only paper-replay promotion and the guarded Gemini Decision 2 fallback. Implementation
landed in `research/{laya_dataset,laya_compare,laya_runner,kaggle_laya_finetune}.py` with
ordered commands in `.docs/research/laya-kaggle-recipe.md`. Two read-only Opus reviews and final
fixes closed the High/Medium findings: mandatory score/fit/base provenance, enforced frozen
range, clean build manifest with recorded evaluation repo state, device/dtype/no-CPU-fallback
checks, numeric-before-Laya,
privacy placeholders before real upload, persistent single OOM retry and no overwrite; 306
research tests and the full Rust flow pass. No real H4 v2 look, scoring, dry-run, training,
upload or Kaggle run happened today. The pinned private base checkpoint is now downloaded to
`/home/fernando/laya-eval/checkpoints/base` (808 MB, revision `55cf4c4...`; manifest sha256
`85ee7375...`, `model.safetensors` sha256 `891102d3...`), verified by `laya_runner.py manifest`;
real Laya `LayaEncoder` measured `head_max_len=192`, `max_positions=8192`, room 575 state
tokens at `max_len=640` and 703 at 768 on synthetic states only (575 fits 640, 576 raises to
768, 704 is rejected). A real forward smoke on 2026-12-25 with a synthetic 42-feature state
(515 tokens, fake token metadata; no dataset rows or H4 look) loaded the base checkpoint on
`cuda:0` in 2.44 s and returned `p_win=0.2403` on 4 forwards (~0.925 s each, `torch.float16`,
0 CPU fallbacks, no truncation); peak GPU memory was 2.427 GB allocated on the 6,144 MiB card,
and the checkpoint manifest was unchanged before/after. Laya warned the base has invalid
temperature entries and clamped one to 0.5 ("uncalibrated"); recorded without config change.
Full fine-tune, H4 zero-shot scoring, Kaggle upload/training and the live recipe remain
unverified; the local 6 GB GPU still does not fit a full fine-tune. First gate is scheduled
for 2027-01-12 02:00 UTC with the conditional count retry on 2027-01-19 02:00 UTC; Rust
runtime is unchanged and paper replay still requires the later parity proof.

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
