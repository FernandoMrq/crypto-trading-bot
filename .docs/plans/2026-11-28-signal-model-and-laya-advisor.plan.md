---
name: Signal model and Laya advisor
overview: "Build a leakage-free dataset, train and calibrate a numeric model, measure whether a fine-tuned Laya adds value, and issue a one-shot holdout verdict; plan 3 of 4 (depends on faithful-replay-and-baselines)."
isProject: false
planner: { model: opus, ceiling: opus }
execution: delegated
todos:
  - id: feature-pipeline
    content: "Compute features from the strategy context with one implementation for replay and live"
    status: completed
    executor: general-purpose
    model: sonnet
    effort: high
  - id: labels-and-splits
    content: "Generate cost-aware labels after the horizon closes and chronological splits with an embargo"
    status: completed
    commit: "302689d feat(dataset): add leakage-free features, labels, and temporal splits"
    executor: general-purpose
    model: sonnet
    effort: high
  - id: gbt-training
    content: "Train and calibrate the gradient-boosted model in the research project and export it"
    status: completed
    executor: general-purpose
    model: sonnet
    effort: medium
  - id: rust-inference-signal
    content: "Run the exported model in Rust with parity checks and compare it against the baselines"
    status: completed
    executor: general-purpose
    model: sonnet
    effort: medium
    commit: "8298d48 feat(model): add calibrated signal model with rust inference"
  - id: laya-evaluation
    content: "Measure zero-shot and fine-tuned Laya on the same temporal folds and decide whether it stays"
    status: in_progress
    executor: inline
  - id: laya-advisor-port
    content: "Wire the promoted Laya checkpoint into the bot as a bounded advisor (only if promoted)"
    status: pending
    executor: general-purpose
    model: sonnet
    effort: medium
  - id: holdout-verdict
    content: "Unlock the holdout once for the frozen model and record the go or no-go verdict"
    status: pending
    executor: inline
---

## Summary

**O que**

Montar um conjunto de treino sem vazamento de futuro, treinar e calibrar um modelo numérico, medir se uma Laya treinada acrescenta algo e dar um veredito único no período trancado.

**Decisões**

- **Features em Rust, uma implementação só**: o mesmo código calcula as features no treino, no replay e ao vivo, então não há diferença entre treino e produção.
- **Rótulo com custo real**: o rótulo é o resultado líquido que o replay do plano 2 dá, calculado só depois que o horizonte fecha.
- **Divisão só no tempo**: treina no passado, valida no futuro, com intervalo de segurança entre os dois; divisão aleatória não existe.
- **Modelo numérico decide**: árvores (LightGBM) com calibração; o ajuste roda em Python e a inferência em Rust via ONNX, com teste de paridade.
- **Laya validada, não assumida**: ela lê texto, então entra como leitora de sinais de texto; fica só se melhorar o modelo numérico nas mesmas janelas.
- **Laya pode rodar dentro do bot**: o fork tem um SDK Rust (`laya-rust`) sobre ONNX Runtime, o mesmo runtime do modelo numérico.
- **Treino da Laya exige volume**: a documentação dela mostra colapso com cerca de 1.100 exemplos; abaixo de 5.000 a fatia registra "dados insuficientes" e para.
- **Veredito único**: o período trancado é aberto uma vez para o modelo congelado; reprovado não vai para o real.
- **Fatias inline**: a avaliação da Laya e o veredito são julgamento, não construção.
- **Quatro commits, um por fase.**

**Arquivos**

- `crates/core/src/features/**` — features puras sobre o contexto e manifesto de features.
- `crates/sim/src/{dataset,labels,splits}.rs` — exportação do conjunto, rótulos e janelas.
- `research/**` — projeto Python (uv) com treino, calibração e exportação.
- `crates/model/**` — inferência ONNX, paridade e estratégia `model_signal`.
- `crates/model/src/laya.rs` — conselheiro Laya (só se promovido).
- `.docs/research/{model-card,laya-evaluation,holdout-verdict}.md` — evidências com números.

**Adiciona**

- Python só para treino: `uv`, `lightgbm`, `scikit-learn`, `onnxmltools`, `pytest`, `ruff`.
- Dependência Rust `ort` (ONNX Runtime).
- Comandos `cryptobot features export` e `cryptobot dataset build`.
- Uso da GPU local de 6 GB ou do Kaggle grátis para o ajuste fino da Laya.

## Plan rules

- Phases group slices; each phase ends in a reviewable milestone.
- Commits: one per phase (named need: the diff is too large to review as one commit). Every commit is green and TDD-first.
- Smallest necessary files and lines; each slice's file list is a ceiling. A new file needs a one-line justification and a re-plan.
- Commit messages follow this repository's log (Conventional Commits, lowercase subject). Never cite AI as co-author.
- Tests are co-located with the slice that introduces the code; no trailing test slice.
- The commit hash is recorded in the frontmatter after each phase commit (re-recorded after an amend).
- Execution is `delegated` with ceiling `opus`; `laya-evaluation` and `holdout-verdict` are inline.
- Test flow before every commit: `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`, plus `uv run ruff check && uv run pytest` in `research/` once it exists.

## Phases

P1 — A dataset whose features and labels respect time.
P2 — A calibrated numeric model that runs in Rust and is compared with the baselines.
P3 — A measured answer on what Laya is worth here.
P4 — One verdict on data nobody tuned on.

## Slices

| Phase | Slice | Objective | Owner | Gates | Depends on |
|---|---|---|---|---|---|
| P1 | `feature-pipeline` | One feature implementation, no lookahead | general-purpose | test flow; truncation canary | plan 2 `point-in-time-feed` |
| P1 | `labels-and-splits` | Cost-aware labels and temporal splits | general-purpose | test flow; leakage tests | `feature-pipeline`; plan 2 `backtest-report-and-holdout` |
| P2 | `gbt-training` | Calibrated model and model card | general-purpose | pytest; calibration report | `labels-and-splits` |
| P2 | `rust-inference-signal` | Rust inference and baseline comparison | general-purpose | test flow; parity test | `gbt-training` |
| P3 | `laya-evaluation` | Keep-or-drop decision for Laya | inline | written evaluation with numbers | `rust-inference-signal` |
| P3 | `laya-advisor-port` | Bounded Laya advisor in the bot | general-purpose | test flow; timeout and parity tests | `laya-evaluation` (promoted) |
| P4 | `holdout-verdict` | Go or no-go on the locked period | inline | verdict report; `production-safety-gate` | `rust-inference-signal`; `laya-evaluation` |

## Slice `feature-pipeline`

**Objective**

Compute model inputs as pure functions over the strategy `Context`, so training and live use the same code and inherit the no-lookahead guarantee.

**Acceptance criteria**

- Each feature is a pure function of `Context` with a name, a version, and its input windows listed in a feature manifest; the manifest has a content hash.
- New-pair features: age in blocks, liquidity in BNB, reserve change over windows, buy and sell counts and volume over windows, unique buyers, largest-buyer share, buy and sell tax, sellability and its method, burned-LP share, and the creator's earlier pairs with the outcomes known at that time.
- Market features from Binance klines: BNB and BTC returns and realized volatility over windows.
- Decision points are configured ages after pair creation (default 2, 5, 15, and 60 minutes).
- A feature whose inputs are stale or inside a gap is `missing`, never zero.
- `cryptobot features export --from <t> --to <t>` writes a Parquet file with the manifest hash in its metadata.
- The truncation-invariance canary from plan 2 passes on the feature output.
- Tests: fixed fixtures give fixed vectors, missing stays missing, truncation invariance.

**Files to read (context budget)**

- `crates/core/src/context.rs`, `crates/core/src/event.rs`, `crates/sim/tests/lookahead.rs`.

**Files to create/modify**

- Create: `crates/core/src/features/mod.rs`, `crates/core/src/features/new_pair.rs`, `crates/core/src/features/market.rs`, `crates/core/src/features/manifest.rs`, `crates/core/tests/features.rs`, `crates/sim/src/dataset.rs`, `config/features.toml`.
- Modify: `crates/core/src/lib.rs`, `crates/core/src/context.rs` (windows the features need), `crates/sim/src/lib.rs`, `crates/bot/src/main.rs` (`features export`).

**Depends on**

Plan 2 `point-in-time-feed`.

**Complexity**

L.

**Owner**

`general-purpose`, sonnet, effort high (training and serving must share this code exactly).

**Gates**

Test flow; truncation canary.

**Verification**

`cargo test -p core features` and `cargo test -p sim lookahead` pass.

**Commit:** `feat(dataset): add leakage-free features, labels, and temporal splits` (shared with `labels-and-splits`)

## Slice `labels-and-splits`

**Objective**

Label each decision point with what the replay engine says would have happened after costs, and split the dataset only by time.

**Acceptance criteria**

- A label is the net outcome of the standard round trip (plan 2 fill model and shared exit rules) from that decision point.
- A label is computed only after its horizon has closed in the data. Classes: `win`, `loss`, `unsellable`, `no_fill`, and `unknown` (horizon open or gap inside); `unknown` rows are excluded from training and counted.
- Splits are chronological walk-forward folds with an embargo at least as long as the horizon between training and validation, so overlapping labels are purged.
- No function produces a random split.
- The holdout period from plan 2 is never included without the unlock.
- An exported column whose availability time is after the decision time fails the export.
- The dataset identifier is the hash of the data manifest, the feature manifest, and the label configuration.
- `cryptobot dataset build` writes features, labels, fold assignments, and a summary with class counts per fold.
- Tests: embargo enforced, label refused before horizon close, future-column rejection, holdout exclusion.

**Files to read (context budget)**

- `crates/sim/src/fill.rs`, `crates/sim/src/holdout.rs`, `crates/sim/src/dataset.rs`, `crates/strategies/src/exits.rs`.

**Files to create/modify**

- Create: `crates/sim/src/labels.rs`, `crates/sim/src/splits.rs`, `crates/sim/tests/dataset.rs`, `config/labels.toml`.
- Modify: `crates/sim/src/dataset.rs`, `crates/sim/src/lib.rs`, `crates/bot/src/main.rs` (`dataset build`).

**Depends on**

`feature-pipeline`; plan 2 `backtest-report-and-holdout`.

**Complexity**

L.

**Owner**

`general-purpose`, sonnet, effort high (label leakage is the most common way a backtest overstates results).

**Gates**

Test flow; leakage tests.

**Verification**

`cargo test -p sim dataset` passes; the build summary shows non-empty folds and the embargo length.

**Commit:** `feat(dataset): add leakage-free features, labels, and temporal splits`

## Slice `gbt-training`

**Objective**

Train a gradient-boosted classifier per fold, calibrate its probabilities, and export it with a model card.

**Acceptance criteria**

- `research/` is a `uv` project; it reads only the dataset files and never recomputes features.
- Training runs per walk-forward fold; hyperparameters are chosen on validation folds only.
- Probabilities are calibrated on validation data (isotonic or Platt, whichever has the lower Brier score).
- The report gives, per fold: Brier score, expected calibration error, a reliability table, precision at the top-scored decile, and class counts.
- The export is an ONNX file plus `model.json` with dataset identifier, feature manifest hash, calibration parameters, thresholds, library versions, and seed.
- The same seed and dataset reproduce the same metrics.
- `.docs/research/model-card.md` records the numbers and states what the model has not been tested on.
- Tests (pytest, synthetic data): calibration lowers calibration error, a shuffled-time dataset is rejected, export round-trips.

**Files to read (context budget)**

- `crates/sim/src/dataset.rs` (file layout), `config/labels.toml`.
- LightGBM and `onnxmltools` docs through the `library-docs` skill.

**Files to create/modify**

- Create: `research/pyproject.toml`, `research/uv.lock` (generated), `research/train_gbt.py`, `research/calibration.py`, `research/tests/test_training.py`, `.docs/research/model-card.md`.
- Modify: `.gitignore` (`research/.venv`, model artifacts), `README.md`.

**Depends on**

`labels-and-splits`.

**Complexity**

M.

**Owner**

`general-purpose`, sonnet, effort medium.

**Gates**

`uv run ruff check && uv run pytest`; calibration report reviewed.

**Verification**

`uv run pytest` passes in `research/`; a training run writes the ONNX file, `model.json`, and the per-fold report.

**Commit:** `feat(model): add calibrated signal model with rust inference` (shared with `rust-inference-signal`)

## Slice `rust-inference-signal`

**Objective**

Serve the exported model inside the Rust bot and measure it against the baselines under the same costs.

**Acceptance criteria**

- `crates/model` loads the ONNX file with `ort` and refuses to load when the feature manifest hash differs from the running code's.
- Parity: Rust predictions match the Python predictions stored in a fixture within `1e-6`.
- A missing feature, a non-finite value, or an out-of-range input yields `NoOpinion`; `NoOpinion` never becomes a buy.
- Inference latency is benchmarked and recorded (target: under 1 ms at the 99th percentile on this machine).
- Strategy `model_signal` buys only when the calibrated probability and the expected value after costs pass configured thresholds; risk limits still apply.
- Every signal records model identifier, feature manifest hash, probability, and threshold.
- A comparison run on validation folds reports `model_signal` against `no_trade`, `buy_every_new_pair`, and `filtered_new_pair`.
- Promotion rule: the model continues to P4 only if it beats `no_trade` and the best baseline, net of costs, in the majority of folds. Otherwise the model card records "no edge found" and P4 is not run.
- Tests: parity, hash mismatch refusal, `NoOpinion` paths, deterministic strategy decisions.

**Files to read (context budget)**

- `crates/core/src/features/manifest.rs`, `crates/core/src/strategy.rs`, `crates/strategies/src/new_pair.rs`, `research/train_gbt.py` (export format).

**Files to create/modify**

- Create: `crates/model/Cargo.toml`, `crates/model/src/lib.rs`, `crates/model/src/onnx.rs`, `crates/model/src/signal.rs`, `crates/model/tests/parity.rs`, `crates/model/tests/fixtures/**`.
- Modify: `Cargo.toml` (member), `crates/bot/src/main.rs` (register `model_signal`), `.docs/research/model-card.md`, `Cargo.lock` (generated).

**Depends on**

`gbt-training`.

**Complexity**

M.

**Owner**

`general-purpose`, sonnet, effort medium.

**Gates**

Test flow; parity test.

**Verification**

`cargo test -p model` passes; the comparison table is in the model card.

**Commit:** `feat(model): add calibrated signal model with rust inference`

## Slice `laya-evaluation`

**Objective**

Answer with numbers whether Laya is worth using here, and in which role.

**Acceptance criteria**

- A JSONL file in the `laya-train` format is built from the dataset: `state` is a text rendering of what was known at decision time (name, symbol, key facts), `expected` is the label class; folds are the ones from `labels-and-splits`.
- Token name and symbol reach Laya as untrusted text; an instruction inside them is data.
- Zero-shot `english` is measured first as the floor.
- `laya-train --dry-run` runs before any training. With fewer than 5,000 training items the slice records "insufficient data", sets `laya-advisor-port` to `cancelled`, and stops.
- Fine-tuning uses the local 6 GB GPU if the dry run fits, otherwise a free Kaggle GPU; the checkpoint revision and calibration report are recorded.
- Three variants are compared on the validation folds: Laya alone, the numeric model alone, and the numeric model with Laya's score as an extra feature.
- Promotion rule: Laya stays only if the combined variant beats the numeric model alone on Brier score and on net result in the majority of folds.
- `.docs/research/laya-evaluation.md` records the table, the decision, and what was not measured.

**Files to read (context budget)**

- `/home/fernando/@me/laya-fork/docs/finetune.md` (lines 1-130: data formats, dry run, update budget).
- `/home/fernando/@me/laya-fork/laya-rust/README.md` and `MODELS.md` (export path for the Rust SDK).
- `.docs/research/model-card.md`, `research/train_gbt.py`.

**Files to create/modify**

- Create: `research/laya_dataset.py`, `research/laya_compare.py`, `research/tests/test_laya_dataset.py`, `.docs/research/laya-evaluation.md`.
- Modify: `research/pyproject.toml`, `research/uv.lock` (generated).

**Depends on**

`rust-inference-signal`.

**Complexity**

M.

**Owner**

Inline (a judgement call that needs the owner's Laya setup and this session's context).

**Gates**

Written evaluation with per-fold numbers.

**Verification**

`uv run pytest` passes; `laya-evaluation.md` states `promoted` or `not promoted` with the table.

**Commit:** `feat(model): evaluate and bound the laya advisor` (shared with `laya-advisor-port`)

## Slice `laya-advisor-port`

**Objective**

Run the promoted Laya checkpoint next to the numeric model without letting it block, widen risk, or break determinism. Cancelled when `laya-evaluation` does not promote.

**Acceptance criteria**

- First step, recorded in the slice: choose in-process inference through `laya-fork/laya-rust` (ONNX Runtime) or the local HTTP `/predict`; in-process is preferred when the checkpoint exports cleanly.
- A call that exceeds its time budget or fails yields `NoOpinion`, and the bot continues with the numeric model alone.
- Laya's output enters only as a model feature or as a veto; it can never approve a trade the numeric model and risk engine rejected, and never changes a limit.
- Answers are cached by checkpoint revision and state hash, so a replay is deterministic and replays offline.
- Parity: Rust answers match the Python answers stored in a fixture within a stated tolerance.
- Tests: timeout to `NoOpinion`, cache determinism, parity, veto-only authority.

**Files to read (context budget)**

- `.docs/research/laya-evaluation.md`, `crates/model/src/signal.rs`, `/home/fernando/@me/laya-fork/laya-rust/README.md`.

**Files to create/modify**

- Create: `crates/model/src/laya.rs`, `crates/model/tests/laya.rs`.
- Modify: `crates/model/Cargo.toml`, `crates/model/src/lib.rs`, `crates/model/src/signal.rs`, `Cargo.lock` (generated).

**Depends on**

`laya-evaluation` with decision `promoted`.

**Complexity**

M.

**Owner**

`general-purpose`, sonnet, effort medium.

**Gates**

Test flow; timeout and parity tests.

**Verification**

`cargo test -p model laya` passes.

**Commit:** `feat(model): evaluate and bound the laya advisor`

## Slice `holdout-verdict`

**Objective**

Evaluate the frozen model and configuration once on the locked period and record whether it may proceed to paper and live.

**Acceptance criteria**

- Model file, feature manifest, thresholds, risk configuration, and simulation configuration are frozen by hash before the unlock.
- The holdout is unlocked exactly once for this model; the access log shows one entry.
- The verdict report gives net result, maximum drawdown, trade count, calibration on the holdout, the latency and slippage sweep, and the share of losses from unsellable tokens.
- `go` requires: positive net result after costs at the default latency, non-negative at 8 blocks, calibration error within the bound set before the unlock, and at least the minimum trade count set before the unlock.
- `no-go` makes the model ineligible for live. Nothing is re-tuned on the holdout; a new attempt needs a new holdout made of newly collected data.
- `.docs/research/holdout-verdict.md` and a machine-readable `verdict.json` (model hash, decision) are written; plan 4's live gate reads the latter.
- The report does not imply future profit.

**Files to read (context budget)**

- `.docs/research/model-card.md`, `.docs/research/laya-evaluation.md`, `config/holdout.toml`, `runs/holdout-access.log`.

**Files to create/modify**

- Create: `.docs/research/holdout-verdict.md`, `config/verdict.json`.
- Modify: `.docs/STATUS.md`.

**Depends on**

`rust-inference-signal` (promoted); `laya-evaluation` (decided).

**Complexity**

S.

**Owner**

Inline (a one-shot decision the owner signs).

**Gates**

Verdict report; `production-safety-gate` documentation-honesty check.

**Verification**

`runs/holdout-access.log` has one entry for the frozen hash; `config/verdict.json` matches the report.

**Commit:** `docs(research): record the holdout verdict`

## Risks and open questions

| Risk | Evidence | Impact | Confidence | Mitigation |
|---|---|---|---|---|
| No edge after costs | Adversarial market; baselines may already lose | The plan ends at "no edge found" | HYPOTHESIS | The promotion rule makes that an explicit, valid outcome |
| Too few labelled examples early | New-token history only grows forward | Unstable folds; Laya training blocked below 5,000 items | CONFIRMED | Class counts per fold in the build summary; wait for data instead of lowering the bar |
| Laya fits text, not numbers | Its API takes a text state; a 192-token head per question | Little lift on numeric signals | CONFIRMED (format); lift unmeasured | It is tested as a text reader and as an extra feature, and dropped if it does not help |
| Laya checkpoint export to the Rust SDK | `laya-rust` exists; export of a fine-tuned checkpoint not tried | May force the HTTP path | UNKNOWN | First step of `laya-advisor-port` |
| Label and exit rule shape the result | The label uses one standard exit | A model tuned to one exit may not transfer | HYPOTHESIS | Exit configuration is part of the dataset identifier |
| Python next to a Rust project | Laya trains only in Python | Two toolchains | CONFIRMED | Python is confined to `research/` and never runs in the bot |
