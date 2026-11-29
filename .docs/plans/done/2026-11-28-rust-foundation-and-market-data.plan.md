---
name: Rust foundation and local market data
overview: "Replace the .NET solution with a Rust workspace and fill an immutable local store with free Binance and BSC/PancakeSwap data; plan 1 of 4 (siblings: faithful-replay-and-baselines, signal-model-and-laya-advisor, paper-and-live-execution)."
isProject: false
planner: { model: opus, ceiling: opus }
execution: delegated
todos:
  - id: workspace-scaffold
    content: "Remove the .NET solution, create the Cargo workspace, and persist the architecture contract"
    status: completed
    executor: inline
    commit: "79050cf feat: replace the .net solution with a rust workspace"
  - id: event-store
    content: "Add the immutable raw-segment store, normalized Parquet tables, and the point-in-time read API"
    status: completed
    executor: general-purpose
    model: sonnet
    effort: high
    commit: "e36af02 feat(store): add immutable event store with point-in-time reads"
  - id: binance-archive
    content: "Download and verify Binance public kline archives into the store"
    status: completed
    executor: general-purpose
    model: sonnet
    effort: medium
    commit: "6c25171 feat(collect): ingest verified binance kline archives"
  - id: bsc-pair-collector
    content: "Collect PancakeSwap V2 new pairs and their events through free RPC endpoints with integrity checks"
    status: completed
    executor: general-purpose
    model: sonnet
    effort: high
  - id: token-snapshot
    content: "Record point-in-time token facts and sellability at capture time"
    status: completed
    executor: general-purpose
    model: sonnet
    effort: high
    commit: "cce93c2 feat(collect): capture pancakeswap pairs and token snapshots"
  - id: collector-daemon
    content: "Run collection continuously with resume, health, and a data-quality report"
    status: completed
    executor: general-purpose
    model: sonnet
    effort: medium
    commit: "926f0d1 feat(bot): run collectors continuously with a data report"
status_note: '2026-11-29: done in 926f0d1 feat(bot): run collectors continuously with a data report'
---

## Summary

**O que**

Trocar a solução .NET parada por um workspace Rust e abastecer uma base local imutável com dados grátis: histórico completo da Binance e pares novos do PancakeSwap V2 na BSC. É o plano 1 de 4 e o único que pode começar agora.

**Decisões**

- **Planos antigos**: os 8 planos .NET de 2026-09-01 foram arquivados em `done/`; os requisitos que valem (proveniência, sem vazamento de futuro, risco fail-closed) foram trazidos para os 4 planos novos.
- **Custo zero, medido em 2026-11-28**: RPC público serve logs só de poucos dias para trás e estado só do bloco atual; Binance dá histórico completo; GeckoTerminal dá 180 dias de candles.
- **Histórico de token novo cresce para frente**: o coletor precisa ficar rodando; o treino fiel de token novo só existe depois de semanas de coleta.
- **Teste de venda na captura**: como não há estado antigo grátis, a simulação de venda roda no momento da captura e fica gravada.
- **Regra do canário**: faixa de blocos que volta vazia só vale como "sem evento" se um par muito ativo também responder nela; senão vira lacuna registrada.
- **Armazenamento**: arquivos brutos imutáveis com checksum, mais tabelas Parquet reconstruíveis; todo registro guarda quando ficou disponível.
- **Execução delegada**: fatias de construção vão para workers Sonnet com briefing fechado; a primeira fatia é inline porque decide a arquitetura.
- **Cinco commits, um por fase**: o diff de um projeto novo é grande demais para revisar de uma vez.

**Arquivos**

- `0 - Client/`, `1 - Core/`, `2 - Adapter/`, `3 - Infra/`, `4 - Tests/`, `MRQ.CryptoBot.sln`, `Arquitetura.md`, `Dependencia.md` — apagados.
- `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `.gitignore`, `README.md`, `CLAUDE.md`, `.docs/STATUS.md` — workspace, contrato de arquitetura e documentação honesta.
- `crates/core/**` — tipos de domínio sem IO (evento, cursor, valores inteiros).
- `crates/store/**` — segmentos brutos, manifesto, Parquet, leitura ponto-no-tempo.
- `crates/collect/**` — coletores Binance e BSC, pool de RPC, snapshots de token.
- `crates/bot/**` — binário `cryptobot` com `collect` e `data report`.
- `config/binance-symbols.toml`, `config/rpc.toml`, `deploy/cryptobot-collect.service` — configuração sem segredos e unidade systemd de exemplo.

**Adiciona**

- Dependências Rust (candidatas, confirmadas na fatia 1): `tokio`, `alloy`, `reqwest`, `clap`, `serde`, `parquet`/`arrow`, `sha2`, `zip`, `tracing`, `thiserror`.
- Diretório de dados fora do git (`CRYPTOBOT_DATA_DIR`, padrão `~/.local/share/cryptobot`).
- Comandos `cryptobot collect binance|bsc|run` e `cryptobot data report`.

## Plan rules

- Phases group slices; each phase ends in a reviewable milestone.
- Commits: one per phase (named need: a greenfield diff is too large to review as one commit). Every commit is green and TDD-first (failing test, then code).
- Smallest necessary files and lines; each slice's file list is a ceiling. A new file needs a one-line justification and a re-plan.
- Commit messages follow this repository's log (Conventional Commits, lowercase subject). Never cite AI as co-author.
- Tests are co-located with the slice that introduces the code; no trailing test slice.
- The commit hash is recorded in the frontmatter after each phase commit (re-recorded after an amend).
- Execution is `delegated` with ceiling `opus`; `workspace-scaffold` is inline.
- Test flow before every commit: `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`.

## Phases

P1 — The repository builds as a Rust workspace with a recorded architecture.
P2 — Data can be stored immutably and read back only up to a point in time.
P3 — Years of Binance history are available locally and verified.
P4 — New PancakeSwap pairs and their token facts are captured faithfully.
P5 — Collection runs unattended and its coverage is measurable.

## Slices

| Phase | Slice | Objective | Owner | Gates | Depends on |
|---|---|---|---|---|---|
| P1 | `workspace-scaffold` | Rust workspace replaces .NET | inline | test flow; architecture contract `ready` | — |
| P2 | `event-store` | Immutable store with point-in-time reads | general-purpose | test flow; property tests | `workspace-scaffold` |
| P3 | `binance-archive` | Verified Binance kline history | general-purpose | test flow; checksum tests | `event-store` |
| P4 | `bsc-pair-collector` | New pairs and pair events from free RPC | general-purpose | test flow; fixture and canary tests | `event-store` |
| P4 | `token-snapshot` | Point-in-time token facts and sellability | general-purpose | test flow; fixture tests | `bsc-pair-collector` |
| P5 | `collector-daemon` | Unattended collection and data report | general-purpose | test flow; restart test | `binance-archive`, `token-snapshot` |

## Slice `workspace-scaffold`

**Objective**

Delete the .NET tree and create a Cargo workspace that builds, lints, and tests. Run the `architecture-discovery` skill and persist the approved contract in `CLAUDE.md`.

**Acceptance criteria**

- The .NET directories, the solution file, and the two architecture notes are removed; git history keeps them.
- Workspace members `crates/core` (no IO, no async, no network dependency) and `crates/bot` (binary `cryptobot`) exist; `cryptobot --version` runs.
- `CLAUDE.md` records the architecture: ports and adapters across crates, dependency direction `bot → collect/store → core`, and the rule that signing code may live only in a future `crates/live` behind a cargo feature.
- `node <kit>/scripts/architecture-contract.mjs --root . --json` returns `ready`.
- Dependency versions come from `cargo add` (current stable); `rust-toolchain.toml` pins the installed stable channel.
- `README.md` describes only what exists; every other capability is marked `[planned]`. No text implies profit.
- `.gitignore` is replaced by a Rust one that also ignores `data/`, `runs/`, `.tmp/`, and `*.keystore.json`.
- `.docs/STATUS.md` points at this plan.
- `crates/core` defines `Cursor` (ordering key: availability time plus sequence) and integer amount types; raw token amounts never use `f64`.

**Files to read (context budget)**

- `README.md`, `.docs/STATUS.md`, `.gitignore` (current content, to replace).
- Kit skills `architecture-discovery` and `rust`.

**Files to create/modify**

- Delete: `0 - Client/**`, `1 - Core/**`, `2 - Adapter/**`, `3 - Infra/**`, `4 - Tests/**`, `MRQ.CryptoBot.sln`, `Arquitetura.md`, `Dependencia.md`.
- Create: `Cargo.toml`, `rust-toolchain.toml`, `CLAUDE.md`, `crates/core/Cargo.toml`, `crates/core/src/lib.rs`, `crates/core/src/cursor.rs`, `crates/core/src/amount.rs`, `crates/bot/Cargo.toml`, `crates/bot/src/main.rs`.
- Generated: `Cargo.lock` (committed, binary project).
- Modify: `README.md`, `.gitignore`, `.docs/STATUS.md`.

**Depends on**

None.

**Complexity**

M.

**Owner**

Inline (architecture decision and deletion need this session's context).

**Gates**

Test flow; architecture contract `ready`; documentation honesty check on `README.md`.

**Verification**

Test flow passes; `cargo run -p cryptobot -- --version` prints the version; `git ls-files | grep -c '\.cs$'` prints `0`.

**Commit:** `feat: replace the .net solution with a rust workspace`

## Slice `event-store`

**Objective**

Add `crates/store`: append-only raw segments with a checksummed manifest, normalized Parquet tables rebuilt from raw, and a read API that never returns data past a cursor.

**Acceptance criteria**

- A raw segment is written to a temporary file, fsynced, then renamed; it is never modified afterwards. The manifest line records source, kind, path, sha256, bytes, cursor range, retrieval time, and source revision.
- Every normalized row carries `event_time` (when it happened) and `available_at` (when the bot could have known it: block time for chain events, candle close time for klines, capture time for snapshots).
- Tables: `klines`, `pairs`, `pair_events`, `token_snapshots`, `gaps`. A missing range is a row in `gaps`, never silence.
- `scan(table, until: Cursor)` returns only rows with `available_at <= until`; this is the single read path later plans give to strategy code.
- Ingesting the same segment twice produces no duplicate rows.
- Rebuilding normalized tables from raw yields identical content hashes.
- A segment whose bytes do not match its manifest checksum is rejected with a typed error.
- The data root is `CRYPTOBOT_DATA_DIR`, default `~/.local/share/cryptobot`, outside git.
- Tests: property test for the `until` bound, idempotent ingest, rebuild determinism, corrupted segment, atomic-write crash simulation.

**Files to read (context budget)**

- `crates/core/src/cursor.rs`, `crates/core/src/amount.rs`, `CLAUDE.md`.
- `parquet`/`arrow` crate docs through the `library-docs` skill.

**Files to create/modify**

- Create: `crates/store/Cargo.toml`, `crates/store/src/lib.rs`, `crates/store/src/raw.rs`, `crates/store/src/manifest.rs`, `crates/store/src/tables.rs`, `crates/store/src/scan.rs`, `crates/store/tests/store.rs`.
- Modify: `Cargo.toml` (member), `crates/core/src/lib.rs` (row types shared with collectors), `Cargo.lock` (generated).

**Depends on**

`workspace-scaffold`.

**Complexity**

L.

**Owner**

`general-purpose`, sonnet, effort high (the availability-time rule is the base of every later no-lookahead guarantee).

**Gates**

Test flow; property tests.

**Verification**

`cargo test -p store` passes, including the `until` property test with at least 1,000 generated cases.

**Commit:** `feat(store): add immutable event store with point-in-time reads`

## Slice `binance-archive`

**Objective**

Download Binance Spot kline archives from `data.binance.vision`, verify each against its `.CHECKSUM`, and normalize them into `klines`.

**Acceptance criteria**

- `config/binance-symbols.toml` lists symbols and intervals (start: `BNBUSDT`, `BTCUSDT`, `ETHUSDT`, `CAKEUSDT` at `1m`) and contains no credentials.
- `cryptobot collect binance --from <YYYY-MM>` fetches monthly archives for complete months and daily archives for the current month; a verified file is never downloaded again.
- A checksum mismatch rejects the file and records a gap; a missing archive records a gap with its HTTP status.
- Timestamps are normalized to one unit; archives that carry microseconds are detected by magnitude and are not mistaken for milliseconds.
- A kline's `available_at` is its close time.
- The unauthenticated REST endpoint (`data-api.binance.vision/api/v3/klines`) fills only the tail that archives do not cover yet; rows from REST are replaced when the archive arrives and both versions stay in raw.
- Missing minutes inside a file are reported as gaps.
- HTTP calls have timeouts, bounded retries with backoff, and a rate limit.
- Tests use a local fixture server or an HTTP trait: checksum mismatch, microsecond fixture, gap detection, resume.

**Files to read (context budget)**

- `crates/store/src/lib.rs`, `crates/store/src/tables.rs`.
- <https://github.com/binance/binance-public-data> (archive layout, checksum, timestamp note).

**Files to create/modify**

- Create: `crates/collect/Cargo.toml`, `crates/collect/src/lib.rs`, `crates/collect/src/http.rs`, `crates/collect/src/binance.rs`, `crates/collect/tests/binance.rs`, `crates/collect/tests/fixtures/binance/**`, `config/binance-symbols.toml`.
- Modify: `Cargo.toml` (member), `crates/bot/src/main.rs` (`collect binance` subcommand), `Cargo.lock` (generated).

**Depends on**

`event-store`.

**Complexity**

M.

**Owner**

`general-purpose`, sonnet, effort medium.

**Gates**

Test flow; checksum and timestamp tests.

**Verification**

`cargo test -p collect binance` passes; a manual run for one symbol and one month ends with a manifest line whose sha256 equals the published checksum.

**Commit:** `feat(collect): ingest verified binance kline archives`

## Slice `bsc-pair-collector`

**Objective**

Collect `PairCreated` from the PancakeSwap V2 factory and each new pair's `Sync`, `Swap`, `Mint`, and `Burn` logs through free RPC endpoints, without ever recording an unavailable range as "no events".

**Acceptance criteria**

- `config/rpc.toml` lists endpoints with no credentials. Each endpoint is probed at start for maximum log range, log support, and state depth; the probe result is logged.
- Requests are rate-limited per endpoint, retried with backoff, and fail over to the next endpoint. A "max block range" error splits the range.
- **Canary rule:** a log query that returns empty counts as "no events" only when a canary query for a permanently active pair (WBNB/USDT) over the same range and endpoint returns logs. Otherwise the range becomes a gap.
- Backfill goes back only as far as the canary proves the range is served; the reached depth is reported.
- Only finalized blocks are ingested; each row stores block number, block hash, log index, and block timestamp. A block-hash mismatch on re-read records a gap and re-fetches.
- Each pair is tracked for a configurable window (default 72 hours after creation) with address-batched queries; the batch size is measured per endpoint.
- Amounts are decoded as 256-bit integers and stored losslessly.
- Collection resumes from a persisted cursor with no duplicate and no skipped block.
- Tests: decoding against real captured log fixtures, canary-empty becomes a gap, failover, range splitting, resume.

**Files to read (context budget)**

- `crates/store/src/lib.rs`, `crates/collect/src/http.rs`.
- `alloy` provider and log-decoding docs through the `library-docs` skill.
- Measured on 2026-11-28: `bsc-rpc.publicnode.com` serves logs with an address filter up to 10,000 blocks per query and returned empty without error at 500,000 blocks back; `bsc-mainnet.public.blastapi.io` serves old state but rate-limits logs; about 192,000 blocks per day; 33 new V2 pairs in 1,000 blocks.

**Files to create/modify**

- Create: `crates/collect/src/rpc_pool.rs`, `crates/collect/src/bsc_pairs.rs`, `crates/collect/tests/bsc_pairs.rs`, `crates/collect/tests/fixtures/bsc/**`, `config/rpc.toml`.
- Modify: `crates/collect/src/lib.rs`, `crates/collect/Cargo.toml`, `crates/bot/src/main.rs` (`collect bsc` subcommand), `Cargo.lock` (generated).

**Depends on**

`event-store`.

**Complexity**

L.

**Owner**

`general-purpose`, sonnet, effort high (endpoint integrity rules decide dataset fidelity).

**Gates**

Test flow; fixture, canary, and resume tests.

**Verification**

`cargo test -p collect bsc_pairs` passes; a 10-minute manual run ends with new rows in `pairs` and `pair_events`, zero unexplained gaps, and the probed limits in the log.

**Commit:** `feat(collect): capture pancakeswap pairs and token snapshots` (shared with `token-snapshot`)

## Slice `token-snapshot`

**Objective**

Record what was knowable about a token at capture time, including whether it could be sold, as immutable rows.

**Acceptance criteria**

- First step, recorded in the slice: check whether the free endpoints support `eth_call` with state overrides. The result selects the sellability method.
- A snapshot is taken at pair detection and then hourly during the tracking window. It stores bytecode hash, name, symbol, decimals, total supply, owner (when exposed), creator address, pair reserves, and the share of LP tokens held by burn addresses.
- **Sellability:** a simulated buy-then-sell round trip at the head block gives `sellable` and the buy and sell tax. Without state-override support, `sellable` is `unknown` and tax is derived from observed swaps of other traders; the method used is stored in the row.
- `unknown` is never coerced to `true`.
- A snapshot's `available_at` is its capture block time; rows are never updated in place.
- Token name and symbol are stored as untrusted text (length-capped, no interpretation).
- Decimals are read from the token contract; no path assumes 18.
- Tests: decoding fixtures, `unknown` stays `unknown`, snapshot immutability, non-standard tokens (missing `owner`, `bytes32` name).

**Files to read (context budget)**

- `crates/collect/src/rpc_pool.rs`, `crates/collect/src/bsc_pairs.rs`, `crates/store/src/tables.rs`.

**Files to create/modify**

- Create: `crates/collect/src/token_snapshot.rs`, `crates/collect/tests/token_snapshot.rs`.
- Modify: `crates/collect/src/lib.rs`, `crates/collect/src/bsc_pairs.rs` (trigger a snapshot on detection), `crates/collect/tests/fixtures/bsc/**`.

**Depends on**

`bsc-pair-collector`.

**Complexity**

L.

**Owner**

`general-purpose`, sonnet, effort high (a wrong sellability flag turns a total loss into a simulated win).

**Gates**

Test flow; fixture tests.

**Verification**

`cargo test -p collect token_snapshot` passes; a manual run shows snapshot rows with a stated sellability method for every new pair.

**Commit:** `feat(collect): capture pancakeswap pairs and token snapshots`

## Slice `collector-daemon`

**Objective**

Run all collectors as one long-lived command and report coverage so the dataset's readiness for replay is a measured fact.

**Acceptance criteria**

- `cryptobot collect run` follows the BSC head and the Binance tail, persists cursors, and flushes cleanly on SIGTERM.
- Killing the process at any point and restarting it leaves no duplicate and no unrecorded gap.
- Logs are structured; no secret or endpoint token is logged.
- `cryptobot data report` prints per table: rows per day, first and last cursor, gap list, sellability-method share, endpoint health, and disk usage.
- `deploy/cryptobot-collect.service` is a systemd user unit example with restart-on-failure.
- `README.md` documents the two commands and the data directory.

**Files to read (context budget)**

- `crates/collect/src/lib.rs`, `crates/bot/src/main.rs`, `crates/store/src/scan.rs`.

**Files to create/modify**

- Create: `crates/collect/src/runner.rs`, `crates/bot/src/report.rs`, `crates/bot/tests/restart.rs`, `deploy/cryptobot-collect.service`.
- Modify: `crates/bot/src/main.rs`, `crates/collect/src/lib.rs`, `README.md`, `.docs/STATUS.md`.

**Depends on**

`binance-archive`, `token-snapshot`.

**Complexity**

M.

**Owner**

`general-purpose`, sonnet, effort medium.

**Gates**

Test flow; kill-and-restart test against a fake RPC.

**Verification**

`cargo test -p cryptobot restart` passes; after a 24-hour run `cryptobot data report` shows continuous coverage or explicit gaps.

**Commit:** `feat(bot): run collectors continuously with a data report`

## Risks and open questions

| Risk | Evidence | Impact | Confidence | Mitigation |
|---|---|---|---|---|
| Free history for new tokens is shallow | 2026-11-29: topic-only logs on 48.club reach 1M-3M blocks back (1,000-block queries); blockrazor reaches 6M-15M back (~31 days, 25-block queries); publicnode caps address filters at 10 | About a month of pair events can be backfilled; older history needs forward collection | CONFIRMED | Topic-only queries filtered locally; daemon keeps collecting forward |
| State-override support on free RPC | 2026-11-29: `eth_call` state overrides work on publicnode and the bnbchain dataseeds; `eth_simulateV1` works on publicnode and bnbchain dataseeds; no endpoint serves old state | Simulated sellability only at capture time; backfilled pairs rely on observed sells | CONFIRMED | `token-snapshot` uses `eth_simulateV1`; plan 2 risk accepts observed sells as evidence |
| Free endpoints change limits or disappear | Three of eight probed endpoints failed | Collection stalls | CONFIRMED | Endpoint pool with probe and failover; free-tier keys are an option that costs nothing |
| Volume of new pairs | About 6,000 new V2 pairs per day by extrapolation | Tracking cost and disk growth | HYPOTHESIS | Tracking window and batch size are configuration; the report shows disk usage |
| Old wallet data in git history | `context.db` is tracked, has a `Wallets` table with a `PrivateKey` column, and the repo has a GitHub remote | Any key stored there must be treated as exposed | CONFIRMED (schema); content not read | Never reuse that wallet; history rewrite is the owner's decision and is not part of this plan |
| Launchpad tokens before migration | four.meme bonding-curve trades are not PancakeSwap events | Early life of those tokens is invisible | HYPOTHESIS | Graduated tokens appear as `PairCreated`; a launchpad collector is a follow-up plan if the report shows it matters |
