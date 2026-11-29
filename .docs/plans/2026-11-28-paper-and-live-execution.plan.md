---
name: Paper and live execution
overview: "Run the bot on live data with simulated fills, then with a dedicated encrypted wallet on PancakeSwap behind evidence gates and hard caps; plan 4 of 4 (depends on faithful-replay-and-baselines and, for live, on the signal-model holdout verdict)."
isProject: false
planner: { model: opus, ceiling: opus }
execution: delegated
todos:
  - id: paper-mode
    content: "Run the strategy pipeline on live data with simulated fills and a decision audit log"
    status: completed
    executor: general-purpose
    model: sonnet
    effort: high
  - id: ops-alerts-and-kill-switch
    content: "Add Telegram alerts, status, and an operator kill switch"
    status: completed
    executor: general-purpose
    model: sonnet
    effort: medium
    commit: "823d3d4 feat(exec): add paper trading with an audit log and kill switch"
  - id: keystore-wallet
    content: "Create and load the bot wallet from an encrypted keystore that never exposes the key"
    status: completed
    executor: general-purpose
    model: opus
    effort: high
    commit: "e2dd632 feat(live): add an encrypted wallet the bot owns"
  - id: pancake-executor
    content: "Build, simulate, and send PancakeSwap V2 swaps with slippage, gas, and recipient limits"
    status: completed
    executor: general-purpose
    model: opus
    effort: high
  - id: nonce-and-reconciliation
    content: "Coordinate nonces and reconcile intents with receipts across crashes"
    status: completed
    executor: general-purpose
    model: sonnet
    effort: high
    commit: "436bdc6 feat(live): add a gated pancakeswap executor with a crash-safe journal"
  - id: live-gate
    content: "Block live trading until evidence, caps, and operator sign-off are present"
    status: in_progress
    executor: inline
---

## Summary

**O que**

Rodar o bot com dado ao vivo e ordens simuladas (fake) e, depois de evidência, com uma carteira própria do bot no PancakeSwap, com tetos rígidos e botão de parada.

**Decisões**

- **Carteira do bot, não a sua MetaMask**: o bot gera a chave localmente e grava um arquivo cifrado em `~/.config/cryptobot/keystore/`; ele só imprime o endereço público.
- **A chave nunca passa pelo chat**: nem para mim, nem para o repositório, nem para log; a senha vem de prompt ou de arquivo fora do repo.
- **MetaMask para olhar e abastecer**: o arquivo cifrado importa no MetaMask ("Importar conta → arquivo JSON").
- **Modo fake não consegue assinar**: o código de assinatura fica em `crates/live`, atrás de uma feature de compilação desligada por padrão; um teste prova a ausência.
- **Real só com evidência**: veredito "go" do plano 3, período mínimo em fake, erro do simulador dentro do limite e tetos configurados.
- **Tetos propostos para a primeira fase real** (você confirma): 0,01 BNB por operação, perda diária de 0,05 BNB e saldo máximo na carteira.
- **Aprovação exata**: nunca aprovação ilimitada de token; destinatário é sempre a própria carteira.
- **Workers Opus em duas fatias**: custódia e montagem de transação movem dinheiro real.
- **Três commits, um por fase.**

**Arquivos**

- `crates/exec/**` — feed ao vivo, executor fake, log de auditoria, alertas, botão de parada.
- `crates/live/**` — keystore, executor PancakeSwap, nonce, reconciliação, portão do modo real.
- `crates/bot/src/main.rs` — comandos `paper`, `status`, `stop`, `wallet`, `live`.
- `config/alerts.toml`, `config/live.toml` — destinos de alerta sem segredo e tetos.
- `.docs/ops/{runbook,live-enablement}.md` — operação e checklist assinado.

**Adiciona**

- Feature de compilação `live` (desligada por padrão).
- Dependências candidatas: assinatura e keystore do `alloy`, `zeroize`, `rpassword`.
- Bot do Telegram (token fora do repositório).
- Testes de integração em fork local (`anvil`), fora da suíte padrão.

## Plan rules

- Phases group slices; each phase ends in a reviewable milestone.
- Commits: one per phase (named need: the diff is too large to review as one commit, and custody is a revert boundary). Every commit is green and TDD-first.
- Smallest necessary files and lines; each slice's file list is a ceiling. A new file needs a one-line justification and a re-plan.
- Commit messages follow this repository's log (Conventional Commits, lowercase subject). Never cite AI as co-author.
- Tests are co-located with the slice that introduces the code; no trailing test slice.
- The commit hash is recorded in the frontmatter after each phase commit (re-recorded after an amend).
- Execution is `delegated` with ceiling `opus`; the two opus workers carry a stated reason; `live-gate` is inline.
- Test flow before every commit: `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo test --workspace --features live`.
- No slice in this plan sends a real transaction. The first real transaction is an operator action after `live-gate`.

## Phases

P1 — The bot trades on live data without being able to sign, and the operator can watch and stop it.
P2 — A wallet exists whose key no person, log, or model ever sees.
P3 — Real swaps are possible only behind evidence, caps, and reconciliation.

## Slices

| Phase | Slice | Objective | Owner | Gates | Depends on |
|---|---|---|---|---|---|
| P1 | `paper-mode` | Live data, simulated fills, audit log | general-purpose | test flow; no-signer test | plan 2 `backtest-report-and-holdout`; plan 1 `collector-daemon` |
| P1 | `ops-alerts-and-kill-switch` | Alerts, status, stop | general-purpose | test flow; redaction test | `paper-mode` |
| P2 | `keystore-wallet` | Encrypted bot wallet | general-purpose | test flow; `security-auditor` | `paper-mode` |
| P3 | `pancake-executor` | Safe swap construction and sending | general-purpose | test flow; fork tests; `security-auditor` | `keystore-wallet` |
| P3 | `nonce-and-reconciliation` | Crash-safe transaction lifecycle | general-purpose | test flow; crash tests | `pancake-executor` |
| P3 | `live-gate` | Evidence and caps before live | inline | `implementation-reviewer`; `production-safety-gate`; operator sign-off | `nonce-and-reconciliation`; plan 3 `holdout-verdict` |

## Slice `paper-mode`

**Objective**

Run the same strategy, risk, and fill code on live events, recording every decision, while the binary is unable to sign.

**Acceptance criteria**

- `LiveFeed` implements `EventFeed` over the collector's finalized head stream; strategies and risk run unchanged.
- `PaperExecutor` applies the plan 2 fill model to live reserves and records the simulated fill.
- `cryptobot paper` runs any registered strategy, including `model_signal`.
- The default build does not contain signing or broadcasting code: `crates/bot` depends on `crates/live` only under the cargo feature `live`, and a test asserts the signer crate is absent from `cargo tree` for the default build.
- The audit log stores, per decision: features, model identifier, probability, risk decision with compared values, intent, and simulated fill.
- For each paper fill, the pair's real reserves over the following blocks are stored, so the simulator's error can be computed later.
- A paper session's results can be compared with a replay over the same period by one command; the difference is reported.
- The mode (`paper`) is stored on every record.
- Tests: no-signer assertion, paper equals replay on a recorded stream, audit record completeness.

**Files to read (context budget)**

- `crates/core/src/feed.rs`, `crates/sim/src/fill.rs`, `crates/collect/src/runner.rs`, `crates/bot/src/main.rs`.

**Files to create/modify**

- Create: `crates/exec/Cargo.toml`, `crates/exec/src/lib.rs`, `crates/exec/src/live_feed.rs`, `crates/exec/src/paper.rs`, `crates/exec/src/audit.rs`, `crates/exec/tests/paper.rs`, `crates/bot/tests/no_signer.rs`.
- Modify: `Cargo.toml` (member), `crates/bot/Cargo.toml` (feature `live`), `crates/bot/src/main.rs` (`paper`), `crates/store/src/tables.rs` (audit table), `Cargo.lock` (generated).

**Depends on**

Plan 2 `backtest-report-and-holdout`; plan 1 `collector-daemon`.

**Complexity**

L.

**Owner**

`general-purpose`, sonnet, effort high (paper results are the evidence the live gate reads).

**Gates**

Test flow; no-signer test.

**Verification**

`cargo test -p exec paper` and `cargo test -p cryptobot no_signer` pass; a one-hour manual paper run writes audit records.

**Commit:** `feat(exec): add paper trading with alerts and a kill switch` (shared with `ops-alerts-and-kill-switch`)

## Slice `ops-alerts-and-kill-switch`

**Objective**

Let the operator see what the bot is doing and stop it at once.

**Acceptance criteria**

- `cryptobot stop` sets the kill-switch flag the risk engine checks before every intent; `cryptobot resume` clears it; both are recorded.
- The kill switch is persisted and stays set across restarts until `cryptobot resume`.
- `cryptobot status` shows mode, open positions, today's result, last event age, model identifier, and kill-switch state.
- Telegram alerts: collector stalled, data gap, spike of `NoOpinion`, daily-loss lock, kill switch changed, and a daily summary.
- The Telegram token is read from a file or credential outside the repository and never appears in logs or errors; a test greps captured logs for the test token.
- An alert failure never blocks trading logic or the kill switch.
- `.docs/ops/runbook.md` covers start, stop, restart after a crash, and what each alert means.
- Tests: kill switch blocks buys and allows sells, redaction, alert failure isolation.

**Files to read (context budget)**

- `crates/core/src/risk.rs`, `crates/exec/src/lib.rs`, `crates/bot/src/main.rs`.

**Files to create/modify**

- Create: `crates/exec/src/alerts.rs`, `crates/exec/src/kill_switch.rs`, `crates/exec/tests/ops.rs`, `config/alerts.toml`, `.docs/ops/runbook.md`.
- Modify: `crates/exec/src/lib.rs`, `crates/bot/src/main.rs` (`status`, `stop`, `resume`), `README.md`.

**Depends on**

`paper-mode`.

**Complexity**

M.

**Owner**

`general-purpose`, sonnet, effort medium.

**Gates**

Test flow; redaction test.

**Verification**

`cargo test -p exec ops` passes; a manual `cryptobot stop` during a paper run rejects the next buy.

**Commit:** `feat(exec): add paper trading with alerts and a kill switch`

## Slice `keystore-wallet`

**Objective**

Give the bot its own wallet whose private key exists only encrypted on disk and briefly in process memory.

**Acceptance criteria**

- `cryptobot wallet new` generates the key locally, writes a Web3 Secret Storage keystore JSON under `~/.config/cryptobot/keystore/` with file mode `0600`, and prints only the address.
- `cryptobot wallet address` prints the address without decrypting.
- The password comes from an interactive prompt or from a file named by `CRYPTOBOT_KEYSTORE_PASSWORD_FILE` (for example a systemd credential). It is never a command-line argument.
- No command prints, exports, or logs the private key or the password. Secret types implement neither `Debug` nor `Display`, and key bytes are zeroized on drop.
- A test runs the wallet commands with a known test key and asserts its hex never appears in captured output or logs.
- The keystore file imports into MetaMask as a JSON account; the runbook documents how the operator watches and funds the wallet.
- All of this lives in `crates/live`; the default build still passes the no-signer test.
- A keystore inside the repository tree is refused.
- Before any signing, the address derived from the decrypted key must equal the configured wallet address; a mismatch refuses to start.
- The runbook documents the backup: the keystore file and its password, both kept outside the repository; losing either loses the funds.
- The runbook states that the key must not be pasted into a chat, an issue, or an AI session.

**Files to read (context budget)**

- `crates/bot/tests/no_signer.rs`, `crates/bot/Cargo.toml`, `CLAUDE.md`.
- `alloy` local signer and keystore docs through the `library-docs` skill.

**Files to create/modify**

- Create: `crates/live/Cargo.toml`, `crates/live/src/lib.rs`, `crates/live/src/keystore.rs`, `crates/live/tests/keystore.rs`.
- Modify: `Cargo.toml` (member), `crates/bot/src/main.rs` (`wallet`, feature-gated), `.docs/ops/runbook.md`, `Cargo.lock` (generated).

**Depends on**

`paper-mode`.

**Complexity**

M.

**Owner**

`general-purpose`, opus, effort high. Reason: design and gate. This code holds custody of real funds.

**Gates**

Test flow with `--features live`; `security-auditor`.

**Verification**

`cargo test -p live keystore --features live` passes, including the no-leak assertion; `cargo test -p cryptobot no_signer` still passes.

**Commit:** `feat(live): add encrypted keystore wallet`

## Slice `pancake-executor`

**Objective**

Turn an approved intent into a PancakeSwap V2 transaction that is simulated before it is sent and cannot send funds anywhere but the bot's own wallet.

**Acceptance criteria**

- Buys and sells use the router's fee-on-transfer-safe swap functions; the router and factory addresses are constants whose bytecode hash is verified against the chain at start.
- Before signing, the transaction target and function selector are checked against an allowlist: the router's swap functions, and the token's `approve` with the router as spender. Anything else is refused.
- A gas reserve in BNB is kept so an open position can always be sold.
- The submission mode is recorded as `public` or `private`; a failed private submission does not fall back to public without a new intent.
- A preflight failure ends the intent; a retry needs a new intent from the strategy and the risk engine.
- Tests use deterministic test keys with a mock or a local fork; no test can reach a mainnet endpoint with a real keystore.
- The chain id must be 56; any other value refuses to start.
- The swap recipient is always the wallet's own address; no code path accepts another recipient.
- Minimum output is derived from the intent's slippage cap; every swap has a deadline.
- Token approval is for the exact amount of the sell, never unlimited.
- The exact transaction is simulated with `eth_call` immediately before sending; a failed simulation records a rejected intent and sends nothing.
- Gas price and gas limit have caps; exceeding one rejects the intent.
- An optional protected RPC endpoint for submission is configuration; the first step of the slice verifies which free protected endpoints for BSC exist and records the finding.
- Before each buy, the wallet balance is checked against the configured maximum; above it the bot refuses to trade.
- Unit tests use a mocked provider: recipient invariant, exact approval, min-out math, cap rejection, simulation failure.
- Integration tests run on a local fork (`anvil`) and are excluded from the default test run.
- This slice sends no transaction to mainnet.

**Files to read (context budget)**

- `crates/core/src/intent.rs`, `crates/sim/src/fill.rs`, `crates/live/src/keystore.rs`, `crates/collect/src/rpc_pool.rs`.
- PancakeSwap V2 router ABI and `alloy` contract-call docs through the `library-docs` skill.

**Files to create/modify**

- Create: `crates/live/src/pancake.rs`, `crates/live/src/preflight.rs`, `crates/live/tests/pancake.rs`, `crates/live/tests/fork.rs`, `config/live.toml`.
- Modify: `crates/live/src/lib.rs`, `crates/live/Cargo.toml`, `Cargo.lock` (generated).

**Depends on**

`keystore-wallet`.

**Complexity**

L.

**Owner**

`general-purpose`, opus, effort high. Reason: design. This code constructs transactions that move real funds.

**Gates**

Test flow with `--features live`; fork tests; `security-auditor`.

**Verification**

`cargo test -p live pancake --features live` passes; `cargo test -p live fork --features live -- --ignored` passes against a local fork.

**Commit:** `feat(live): add gated pancakeswap execution with reconciliation` (shared with `nonce-and-reconciliation` and `live-gate`)

## Slice `nonce-and-reconciliation`

**Objective**

Make the transaction lifecycle crash-safe: no double send, no lost position, and positions derived from receipts.

**Acceptance criteria**

- One writer owns the nonce; its state is persisted before a transaction is broadcast.
- Each intent has an idempotency key; after a crash at any point, restart never sends the same intent twice.
- The position book is built from receipts and on-chain balances, not from what the bot intended.
- Intent states are `prepared`, `signed`, `submitted`, `confirmed`, `failed`, and `unknown`. A submitted hash alone never counts as success; `unknown` goes to reconciliation, never to a blind retry.
- Retry classes: a revert or validation failure is not retried; a provider outage is retried within a bound; an uncertain broadcast is reconciled first.
- On shutdown the bot stops taking intents and leaves signed or submitted transactions for reconciliation at the next start.
- A pending transaction past its deadline is replaced or cancelled under a gas cap; the outcome is recorded.
- On start, the bot reconciles persisted intents with the chain before accepting new intents.
- The actual fill from the receipt is stored next to the simulated fill for the same intent.
- With the kill switch set, reconciliation and sells continue; buys stop.
- Tests: crash between sign and broadcast, crash after broadcast before receipt, duplicate delivery, replaced transaction, reverted transaction.

**Files to read (context budget)**

- `crates/live/src/pancake.rs`, `crates/exec/src/audit.rs`, `crates/exec/src/kill_switch.rs`.

**Files to create/modify**

- Create: `crates/live/src/nonce.rs`, `crates/live/src/reconcile.rs`, `crates/live/tests/lifecycle.rs`.
- Modify: `crates/live/src/lib.rs`, `crates/store/src/tables.rs` (intent and receipt tables).

**Depends on**

`pancake-executor`.

**Complexity**

L.

**Owner**

`general-purpose`, sonnet, effort high (state-machine correctness under crashes).

**Gates**

Test flow with `--features live`; crash tests.

**Verification**

`cargo test -p live lifecycle --features live` passes.

**Commit:** `feat(live): add gated pancakeswap execution with reconciliation`

## Slice `live-gate`

**Objective**

Make live trading impossible to start by accident or without evidence, and small when it does start.

**Acceptance criteria**

- `cryptobot live` exists only in a build with the feature `live` and refuses to start unless every item holds:
  - `config/verdict.json` says `go` for the exact model hash configured;
  - the paper period for this model and configuration is at least 14 days with at least 100 paper trades (defaults; the operator signs the numbers);
  - the median difference between simulated fills and the real reserves recorded after them is inside the configured bound;
  - `config/live.toml` sets maximum spend per trade, daily loss limit, and maximum wallet balance;
  - the kill switch was exercised in paper mode and the record exists;
  - `live.enabled = true` and the keystore loads.
- The refusal message lists each missing item.
- First-stage caps are proposals the operator confirms: 0.01 BNB per trade, 0.05 BNB daily loss, and a wallet balance cap. Raising a cap is a recorded configuration change.
- A live session writes a daily comparison of live fills against paper fills; divergence beyond the bound sets the kill switch.
- `.docs/ops/live-enablement.md` is the signed checklist. `README.md` separates implemented from planned capability and makes no profit claim.
- Tests: each missing item blocks the start, the caps are enforced, divergence triggers the kill switch.
  - Prerequisite, done (2026-11-29, security audit of `pancake-executor` and `nonce-and-reconciliation`, commit `ed1cecc fix(live): close the paths around the gated executor`): broadcast only through `Executor::submit`/`cancel` (signing, `send_raw`, journal writes `pub(crate)`; test hooks behind the `test-hooks` feature, which the `cryptobot` live build cannot reach; both checked by tests in `crates/bot/tests/no_signer.rs`).
  - Prerequisite, done: the gate token is now `gate_signature`, an EIP-191 signature by the bot wallet over a digest of the whole `config/live.toml` (caps, chain id, wallet, submission mode and `submit_url`, `read_urls`, journal and kill-switch dirs, `max_tax_bps`, `daily_loss_wei`, `max_ttl_ms`, `confirm_blocks`, `verdict_sha256`, `checklist_sha256`), made by `cryptobot live approve` with the keystore password and verified by ecrecover at start; any edit invalidates it. The two sha256 fields are bound but not yet checked against the files: that check belongs to this slice.
  - Prerequisite, done: `max_tax_bps` (measured tax wins), `daily_loss_wei` from the journal (net BNB outflow per UTC day), risk decision bound to its intent, `max_ttl_ms`, saturating deadline arithmetic, swap gas price at most 8/9 of the cancel cap, signer recovered before `signed`, calldata read-back equal to what was built.
  - Prerequisite, done: reconciliation checks the chain id first, accepts only final receipts (`finalized` block, `confirm_blocks` deep), records `foreign_nonce_use` with the kill switch set instead of guessing `replaced`, and the next nonce must equal the journal's; the journal poisons itself after a failed append and treats any complete unparsable line as corrupt; `live status` is read-only; endpoint URLs are redacted in journal reasons and CLI errors; one submit endpoint, no failover, never a read host when private; `cryptobot live cancel <key>`; runbook corrected.
  - Paper evidence clock started 2026-11-29 07:01 local: `cryptobot-paper` (user unit via `systemd-run`, `filtered_new_pair`, `--lag-secs 120`) runs against the collector, which is at the chain head with token snapshots and 0 gaps.
  - Still required before the first live send: run the fork test (`cargo test -p bot-live --test fork -- --ignored` against a local `anvil` fork); it compiles but has never run on this machine (`anvil` not installed), and its finality step (`anvil_mine`) is unverified.

**Files to read (context budget)**

- `config/verdict.json`, `crates/exec/src/audit.rs`, `crates/live/src/lib.rs`, `crates/core/src/risk.rs`, `.docs/research/holdout-verdict.md`.

**Files to create/modify**

- Create: `crates/live/src/gate.rs`, `crates/live/tests/gate.rs`, `.docs/ops/live-enablement.md`.
- Modify: `crates/live/src/lib.rs`, `crates/bot/src/main.rs` (`live`, feature-gated), `config/live.toml`, `README.md`, `.docs/STATUS.md`.

**Depends on**

`nonce-and-reconciliation`; plan 3 `holdout-verdict`.

**Complexity**

M.

**Owner**

Inline (the thresholds and the sign-off are the operator's decision in this session).

**Gates**

Test flow with `--features live`; `implementation-reviewer`, then `production-safety-gate`; operator sign-off on the checklist.

**Verification**

`cargo test -p live gate --features live` passes; `cryptobot live` on an unsigned setup prints the full list of missing items and exits non-zero.

**Commit:** `feat(live): add gated pancakeswap execution with reconciliation`

## Risks and open questions

| Risk | Evidence | Impact | Confidence | Mitigation |
|---|---|---|---|---|
| Loss of real funds | Live trading of new tokens | Up to the wallet balance | CONFIRMED | Dedicated wallet, balance cap, per-trade and daily caps, kill switch, staged start |
| Scope change from the 2026-09-01 plans | They limited automatic trading to an allowlisted liquid universe and kept new tokens in observation | New tokens are now traded automatically | CONFIRMED | Owner's explicit request; bounded by the sellability rule, the caps, and the live gate |
| Sandwich attacks on public submission | Public mempool visibility | Worse fills than simulated | HYPOTHESIS | Slippage cap; protected endpoint if a free one is verified; live-versus-paper divergence stops the bot |
| Free protected RPC for BSC | Not verified | May have none at zero cost | UNKNOWN | First step of `pancake-executor`; public submission with tight slippage is the fallback |
| Simulator optimism | Plan 2 model is an approximation | Paper results overstate live | HYPOTHESIS | Paper stores real reserves after each fill; the gate bounds the error |
| `anvil` not installed | Not checked | Fork tests cannot run | UNKNOWN | Fork tests are opt-in; the slice installs or documents the tool |
| Key exposure by operator habit | Old repo tracked a database with a `PrivateKey` column | Stolen funds | CONFIRMED (history) | Keystore outside the repo, refusal of in-repo keystores, runbook rule, `.gitignore` entry |
| Signing with a key that is not the funded wallet | `live::unlock` only checks the decrypted key against the keystore file's own `address` field, which a swapped file also satisfies | Funds sent to or signed from an unintended address | CONFIRMED (design) | `pancake-executor` must, before any signing, require the decrypted address to equal the wallet address from `config/live.toml` and refuse to start otherwise |
