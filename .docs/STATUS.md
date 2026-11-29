---
state: em andamento
next_step: "Plan 4 live-gate: fork test (needs anvil, operator ok to install Foundry) and 14 days / 100 trades of paper (started 2026-11-29); plan 3 retrain, laya-evaluation and holdout-verdict once snapshot data exists"
blocker: "Plan 3 waits for data: >= 5,000 win/loss/unsellable items with token snapshots (about one week of collection), then a real holdout period in config/holdout.toml"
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
