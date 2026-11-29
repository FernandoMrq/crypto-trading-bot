---
name: Faithful replay and baseline strategies
overview: "Replay the local store as if it were live, with no future data, real costs, and fail-closed risk, then measure rule-based baselines; plan 2 of 4 (depends on rust-foundation-and-market-data)."
isProject: false
planner: { model: opus, ceiling: opus }
execution: delegated
todos:
  - id: point-in-time-feed
    content: "Define the event feed and strategy contracts so a decision can only see already-delivered events"
    status: completed
    executor: general-purpose
    model: opus
    effort: high
  - id: fill-and-cost-model
    content: "Model latency, AMM fills, taxes, gas, failed transactions, and unsellable tokens"
    status: completed
    executor: general-purpose
    model: opus
    effort: high
    commit: "407a99c feat(sim): add no-lookahead replay with realistic fills"
  - id: intent-and-risk
    content: "Add order intents and the fail-closed risk engine with a kill switch"
    status: completed
    executor: general-purpose
    model: sonnet
    effort: medium
    commit: "3923ead feat(core): add order intents and a fail-closed risk engine"
  - id: baseline-strategies
    content: "Implement rule-based baselines for new pairs and a kline momentum check"
    status: completed
    executor: general-purpose
    model: sonnet
    effort: medium
  - id: backtest-report-and-holdout
    content: "Produce deterministic run reports with walk-forward windows and a locked holdout period"
    status: completed
    executor: general-purpose
    model: sonnet
    effort: high
    commit: "a43ca78 feat(sim): add baseline strategies and reproducible reports"
status_note: '2026-11-29: done in a43ca78 feat(sim): add baseline strategies and reproducible reports'
---

## Summary

**O que**

Rodar os dados locais como se fosse tempo real: a estratégia só enxerga o que já tinha acontecido, cada ordem paga os custos reais e passa por um motor de risco. No fim, estratégias-regra simples dão a régua que qualquer modelo precisa bater.

**Decisões**

- **Mesmo código do ao vivo**: a estratégia recebe eventos por um contrato único; replay e ao vivo só trocam a fonte.
- **Sem futuro por construção**: a estratégia não tem acesso à base, só ao contexto já entregue; três testes-canário provam isso.
- **Entrada nunca no bloco zero**: a ordem executa no bloco da decisão mais a latência (padrão 4 blocos, varredura 2/4/8/20), porque a ordem dentro do mesmo bloco não é reproduzível.
- **Preenchimento pessimista**: vale o pior preço entre o início e o fim do bloco de execução.
- **Token que não vende vale zero**: liquidez removida ou venda bloqueada zera a posição.
- **Período final trancado**: o replay recusa ler o período de validação final sem destrancar, e cada destrave fica registrado.
- **Binance só no replay**: serve para validar o motor com muito dado; execução em corretora está fora do escopo.
- **Workers Opus em duas fatias**: o contrato sem futuro e o modelo de custo são decisões de desenho; erro ali falsifica todo resultado.
- **Três commits, um por fase.**

**Arquivos**

- `crates/core/src/{event,feed,context,strategy,intent,risk}.rs` — contratos de evento, estratégia, intenção de ordem e risco.
- `crates/sim/**` — feed de replay, modelo de preenchimento e custo, relatório, trava do período final.
- `crates/strategies/**` — estratégias-regra e regras de saída.
- `crates/bot/src/main.rs` — comando `cryptobot replay`.
- `config/risk.toml`, `config/sim.toml`, `config/holdout.toml` — limites, latência e período trancado.

**Adiciona**

- Comando `cryptobot replay` e diretório `runs/<id>/` (fora do git) com métricas e operações.
- Dependência de teste `proptest`.

## Plan rules

- Phases group slices; each phase ends in a reviewable milestone.
- Commits: one per phase (named need: a greenfield diff is too large to review as one commit). Every commit is green and TDD-first.
- Smallest necessary files and lines; each slice's file list is a ceiling. A new file needs a one-line justification and a re-plan.
- Commit messages follow this repository's log (Conventional Commits, lowercase subject). Never cite AI as co-author.
- Tests are co-located with the slice that introduces the code; no trailing test slice.
- The commit hash is recorded in the frontmatter after each phase commit (re-recorded after an amend).
- Execution is `delegated` with ceiling `opus`; the two opus workers carry a stated reason in their slice.
- Test flow before every commit: `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`.

## Phases

P1 — A replay engine that cannot see the future and charges real costs.
P2 — Every order is an explicit intent approved by a fail-closed risk engine.
P3 — Baselines are measured in reproducible reports, with the final period locked.

## Slices

| Phase | Slice | Objective | Owner | Gates | Depends on |
|---|---|---|---|---|---|
| P1 | `point-in-time-feed` | No-lookahead feed and strategy contracts | general-purpose | test flow; lookahead canaries; `implementation-reviewer` | plan 1 `event-store` |
| P1 | `fill-and-cost-model` | Realistic execution outcome | general-purpose | test flow; on-chain reproduction test; `implementation-reviewer` | `point-in-time-feed` |
| P2 | `intent-and-risk` | Fail-closed risk decisions | general-purpose | test flow; property tests | `fill-and-cost-model` |
| P3 | `baseline-strategies` | Rule-based benchmarks | general-purpose | test flow; deterministic fixtures | `intent-and-risk` |
| P3 | `backtest-report-and-holdout` | Reproducible reports and holdout lock | general-purpose | test flow; golden and determinism tests | `baseline-strategies` |

## Slice `point-in-time-feed`

**Objective**

Define how events reach a strategy so that the same strategy code runs in replay, paper, and live, and so that reading the future is impossible by construction, not by discipline.

**Acceptance criteria**

- `EventFeed` yields events ordered by `(available_at, sequence)` with a deterministic tie-break across sources.
- `Strategy::on_event(&mut self, ctx: &Context, event: &Event) -> Vec<OrderIntent>`; `Context` exposes only state built from events already delivered. Strategy code has no handle to the store.
- `ReplayFeed` merges `klines`, `pairs`, `pair_events`, and `token_snapshots` from `store::scan` by `available_at`. A kline is delivered at its close.
- The crate that holds strategies does not depend on `store`; a test asserts this on `cargo tree` output.
- **Canary 1, truncation invariance:** decisions up to time T are identical whether the feed ends at T or later.
- **Canary 2, future poisoning:** replacing every event after T with garbage leaves decisions before T unchanged.
- **Canary 3, gap honesty:** a recorded gap is delivered as a `Gap` event, and `Context` marks affected pairs as stale.
- Canaries run against a deliberately cheating test strategy first and must catch it.

**Files to read (context budget)**

- `crates/store/src/scan.rs`, `crates/store/src/tables.rs`, `crates/core/src/cursor.rs`, `CLAUDE.md`.

**Files to create/modify**

- Create: `crates/core/src/event.rs`, `crates/core/src/feed.rs`, `crates/core/src/context.rs`, `crates/core/src/strategy.rs`, `crates/sim/Cargo.toml`, `crates/sim/src/lib.rs`, `crates/sim/src/replay_feed.rs`, `crates/sim/tests/lookahead.rs`.
- Modify: `crates/core/src/lib.rs`, `Cargo.toml` (member), `CLAUDE.md` (dependency rule for strategies), `Cargo.lock` (generated).

**Depends on**

Plan 1 `event-store`.

**Complexity**

L.

**Owner**

`general-purpose`, opus, effort high. Reason: design. This contract is the fidelity guarantee the whole project rests on.

**Gates**

Test flow; the three canaries; `implementation-reviewer`.

**Verification**

`cargo test -p sim lookahead` passes; the cheating strategy fails canaries 1 and 2 as asserted.

**Commit:** `feat(sim): add no-lookahead replay with realistic fills` (shared with `fill-and-cost-model`)

## Slice `fill-and-cost-model`

**Objective**

Turn an approved intent into the outcome a real transaction would most plausibly have had, erring against the bot.

**Acceptance criteria**

- An intent decided at block N executes at block N + `latency_blocks` (default 4, configuration in `config/sim.toml`); execution in the decision block is not expressible.
- The fill uses the constant-product formula with 256-bit integers, the 0.25% PancakeSwap V2 fee, and the bot's own price impact.
- The fill price is the worse of the reserves at the start and at the end of the execution block.
- The decision sees only the latest snapshot available at decision time; settlement uses what the chain recorded afterwards (actual tax, actual reserves).
- If the realized output is below the intent's `min_receive`, the transaction fails: gas is paid, no position opens.
- A position whose pair lost its liquidity, or whose token proved unsellable, settles at zero.
- Gas is `gas_units(operation) x gas_price`, with conservative configured values. `shortcut: constant gas price, upgrade when collected block gas prices show it matters`.
- Approval gas is charged on the first buy of each token.
- Reproduction test: for captured real swaps of a tax-free token, the model computes the on-chain `amountOut` exactly from the preceding `Sync` reserves.
- Tests: reproduction, rug to zero, slippage failure pays gas, buy and sell tax applied, latency sweep changes outcomes monotonically on a trending fixture.

**Files to read (context budget)**

- `crates/core/src/event.rs`, `crates/core/src/context.rs`, `crates/core/src/amount.rs`.
- `crates/collect/tests/fixtures/bsc/**` (real logs for the reproduction test).

**Files to create/modify**

- Create: `crates/sim/src/fill.rs`, `crates/sim/src/costs.rs`, `crates/sim/tests/fill.rs`, `config/sim.toml`.
- Modify: `crates/sim/src/lib.rs`.

**Depends on**

`point-in-time-feed`.

**Complexity**

L.

**Owner**

`general-purpose`, opus, effort high. Reason: design. An optimistic cost model makes every backtest lie.

**Gates**

Test flow; on-chain reproduction test; `implementation-reviewer`.

**Verification**

`cargo test -p sim fill` passes with the reproduction test exact to the wei.

**Commit:** `feat(sim): add no-lookahead replay with realistic fills`

## Slice `intent-and-risk`

**Objective**

Make every order an explicit, auditable intent and put a deterministic risk engine between strategy and execution.

**Acceptance criteria**

- `OrderIntent` states reason, strategy version, configuration hash, input cursor, expiry, maximum spend, minimum receive, and risk budget. Buy and sell are distinct; a strategy cannot produce a transfer.
- The risk engine returns `Approve` or `Reject(reason)`; missing or stale data rejects. No path approves by default.
- Limits in `config/risk.toml`: maximum spend per trade, maximum open positions, per-token exposure, daily loss, data age, minimum pair liquidity, and maximum tax.
- Sellability evidence is required before a buy: either the latest snapshot says `Yes` (simulated round trip), or at least `min_observed_sells` swaps that sold the token for WBNB, from addresses other than the pair creator, happened before the decision. `Unknown` alone rejects. (Free endpoints serve no archive state, so backfilled pairs only have the observed evidence; measured 2026-11-29.)
- A kill-switch flag rejects every new buy; sells and reads stay allowed.
- Reaching the daily loss limit locks buys until the next day.
- Every decision is recorded with the rule version and the values it compared.
- Risk limits cannot be changed by a strategy or a model output.
- Tests: boundary values, stale data, daily-loss lock, kill switch, property test that an approved intent never exceeds any limit.

**Files to read (context budget)**

- `crates/core/src/strategy.rs`, `crates/core/src/context.rs`, `crates/sim/src/fill.rs`.

**Files to create/modify**

- Create: `crates/core/src/intent.rs`, `crates/core/src/risk.rs`, `crates/core/tests/risk.rs`, `config/risk.toml`.
- Modify: `crates/core/src/lib.rs`, `crates/core/src/strategy.rs`, `crates/sim/src/lib.rs` (route intents through risk).

**Depends on**

`fill-and-cost-model`.

**Complexity**

M.

**Owner**

`general-purpose`, sonnet, effort medium.

**Gates**

Test flow; property tests.

**Verification**

`cargo test -p core risk` passes.

**Commit:** `feat(core): add order intents and a fail-closed risk engine`

## Slice `baseline-strategies`

**Objective**

Provide the benchmarks a model must beat, and one strategy on abundant Binance data that exercises the engine end to end.

**Acceptance criteria**

- `no_trade`: never trades.
- `buy_every_new_pair`: buys each new pair after a minimum age; shows what the unfiltered market pays.
- `filtered_new_pair`: buys when liquidity, tax, burned-LP share, sellability, and age pass configured thresholds.
- `kline_momentum`: a breakout rule on Binance klines, replay only.
- Exit rules are one shared module: take profit, stop loss, time limit, and liquidity-drop exit.
- Each strategy has a version string and a configuration hash that appear in its intents.
- Tests: fixed fixture streams give fixed decisions.

**Files to read (context budget)**

- `crates/core/src/strategy.rs`, `crates/core/src/context.rs`, `crates/core/src/intent.rs`.

**Files to create/modify**

- Create: `crates/strategies/Cargo.toml`, `crates/strategies/src/lib.rs`, `crates/strategies/src/exits.rs`, `crates/strategies/src/new_pair.rs`, `crates/strategies/src/kline_momentum.rs`, `crates/strategies/tests/baselines.rs`, `config/strategies.toml`.
- Modify: `Cargo.toml` (member), `Cargo.lock` (generated).

**Depends on**

`intent-and-risk`.

**Complexity**

M.

**Owner**

`general-purpose`, sonnet, effort medium.

**Gates**

Test flow; deterministic fixture tests.

**Verification**

`cargo test -p strategies` passes.

**Commit:** `feat(sim): add baseline strategies and reproducible reports` (shared with `backtest-report-and-holdout`)

## Slice `backtest-report-and-holdout`

**Objective**

Make each replay a reproducible artifact and protect the final evaluation period from being tuned on.

**Acceptance criteria**

- `cryptobot replay --strategy <name> --from <t> --to <t> --seed <n>` writes `runs/<id>/` with `run.json` (configuration hash, data manifest hash, git commit, seed), the trade list, the equity curve, and `metrics.json`.
- Metrics: net result in BNB, maximum drawdown, trade count, win rate, fees, gas, failed transactions, losses from unsellable tokens, and turnover. Gross result is shown separately and never as the headline.
- The same inputs produce a byte-identical `metrics.json`.
- A sensitivity sweep reruns the strategy at latency 2, 4, 8, and 20 blocks and at several slippage caps.
- Walk-forward windows are a built-in mode; a random split does not exist.
- `config/holdout.toml` defines the final period once. A replay that intersects it is refused without `--unlock-holdout`, and each unlock is appended to `runs/holdout-access.log` with time, range, and configuration hash.
- Ranges that contain recorded gaps are flagged in the report.
- No output claims or implies future profit.
- Tests: golden metrics on a fixture dataset, determinism by hash, holdout refusal, gap flag.

**Files to read (context budget)**

- `crates/sim/src/lib.rs`, `crates/sim/src/fill.rs`, `crates/strategies/src/lib.rs`, `crates/bot/src/main.rs`.

**Files to create/modify**

- Create: `crates/sim/src/report.rs`, `crates/sim/src/holdout.rs`, `crates/sim/tests/report.rs`, `crates/sim/tests/fixtures/**`, `config/holdout.toml`.
- Modify: `crates/sim/src/lib.rs`, `crates/bot/src/main.rs` (`replay` subcommand), `crates/bot/Cargo.toml`, `README.md`, `.docs/STATUS.md`.

**Depends on**

`baseline-strategies`.

**Complexity**

L.

**Owner**

`general-purpose`, sonnet, effort high (determinism and the holdout lock are evidence later gates rely on).

**Gates**

Test flow; golden, determinism, and holdout tests.

**Verification**

`cargo test -p sim report` passes; two manual runs with the same arguments produce the same `metrics.json` sha256.

**Commit:** `feat(sim): add baseline strategies and reproducible reports`

## Risks and open questions

| Risk | Evidence | Impact | Confidence | Mitigation |
|---|---|---|---|---|
| Baselines may show no edge | New-token markets are adversarial | The honest result can be "do not trade" | HYPOTHESIS | `no_trade` is a baseline; a negative report is a valid outcome |
| Competing bots are not in the data as intent | Only their settled trades are recorded | Fills may still be optimistic | HYPOTHESIS | Worse-of-block pricing and latency sweep; plan 4 measures paper against real fills |
| Too little new-token history at first | Plan 1 risk: forward collection | Reports on new pairs start with few weeks | CONFIRMED | Engine validated on Binance data; holdout is defined only when enough days exist |
| Same-block ordering | Cannot be reproduced from logs | Block-zero entries cannot be simulated | CONFIRMED | Minimum entry is decision block plus latency |
| Token tax is invisible in pair logs | A V2 pair measures input by balance delta, so its Swap amounts always match the constant product | Replay tax comes only from `simulate_v1` snapshots, else a pessimistic 10% per side | CONFIRMED | Snapshots for live pairs; `unknown_tax_bps` default |
| Sell evidence can be faked | Router-mediated sells hide the real seller, so a creator selling via the router counts | Honeypots that let insiders sell may pass in replay | CONFIRMED | `min_sell_evidence = 3`; live buys also need a `Yes` snapshot (plan 4 gate) |
