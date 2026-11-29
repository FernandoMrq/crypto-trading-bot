---
state: em andamento
next_step: "Slice feature-pipeline of .docs/plans/2026-11-28-signal-model-and-laya-advisor.plan.md (plan 3)"
blocker: ""
updated: 2026-11-29
verify: "cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace"
owner_repo: ""
---

# Status

## Current focus

Rust rewrite of the BSC/PancakeSwap new-pair bot. The .NET solution was removed. Four plans run in order:

1. `done/2026-11-28-rust-foundation-and-market-data.plan.md` — workspace and local data (done; collector runs as `cryptobot-collect.service`)
2. `done/2026-11-28-faithful-replay-and-baselines.plan.md` — no-lookahead replay and baselines (done)
3. `2026-11-28-signal-model-and-laya-advisor.plan.md` — numeric model, Laya evaluation, holdout verdict (active)
4. `2026-11-28-paper-and-live-execution.plan.md` — paper trading, wallet, gated live trading

## Open cards

| Card | Role | State | Since |
|---|---|---|---|
