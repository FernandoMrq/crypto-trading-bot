# Rust port: strategy and Laya

Date: 2026-12-21. Status: **in progress** after the operator approved starting the port.
The existing Rust workspace already contained the rule strategies, GBT ONNX inference and the
`model_signal` gate; this port closes the gaps needed to run the model-backed strategy in paper
mode and to bring Laya into Rust under bounded, veto-only authority.

## Landed in this increment

- **Strategy in paper:** `cryptobot paper --strategy model_signal --model-dir <dir>` and
  `paper-compare` now build `model_signal` through the same `StrategyConfigs` path as replay.
  `PaperStatus` and the audit `run_start` record carry the model identifier (previously
  hardcoded `none`).
- **Bounded Laya advisor (`crates/model/src/laya.rs`):** point-in-time state rendering matching
  `research/laya_dataset.py` (untrusted text sanitization/cap and Python-compatible `.6g`
  feature formatting), per-checkpoint-revision and state-hash cache, timeout/error/non-finite
  or out-of-range probability to `NoOpinion`, and veto-only authority through `LayaVeto`.
- **Veto-only integration:** `ModelSignal::with_laya` checks the rendered state only after the
  numeric model already wants to buy; a low Laya probability removes the signal, a high score
  cannot create a buy, and failures/timeouts keep the numeric decision. Identity and config hash
  include checkpoint revision, timeout, backend identity and threshold.
- **Local Laya HTTP backend:** `LayaHttpBackend` posts the fixed outcome question to a local
  `laya-serve` process at `POST /v1/systemone`, validates the base URL (plain http, no
  credentials/query/fragment), applies the call timeout and reads
  `answers.outcome.probabilities.win`. Transport, HTTP and malformed-response errors become
  `NoOpinion`.
- **Bot flags:** `replay`, `paper` and `paper-compare` accept `--laya-url`, `--laya-revision`,
  `--laya-timeout-ms` (default 1000) and `--laya-min-win-probability` (default 0.5). Missing
  revision or bad URL is refused; non-`model_signal` strategies ignore the flags.

## Backend decision recorded

The first step chose the **local HTTP** path rather than in-process `laya-rust`/ONNX because
there is no promoted fine-tuned checkpoint or Python parity fixture to export and verify yet
(gate: 6/5,000 trainable items with text). The HTTP server is expected local and unauthenticated;
`laya-serve`'s `/v1/systemone` wire shape is exercised by a local fake server in tests.

## Safety and evidence

- Tests cover Python-parity state formatting, cache hits and per-revision keys, timeout and
  failure fallback, threshold edge, numeric hold never approved by Laya, point-in-time state
  contents, HTTP protocol/error mapping and paper CLI model/Laya flag wiring.
- No risk limit was changed; Laya can only veto and no live code path is involved.
- Offline evaluations remain: Laya `insufficient data` (gate 6/5,000 trainable items with text)
  and strategy overall `insufficient data`; no promotion is claimed.

## Not done yet / next steps

- No in-process `laya-rust`/ONNX adapter or promoted checkpoint is wired: there is no
  fine-tuned checkpoint or parity fixture yet. Once a checkpoint exists, export it and add an
  in-process backend behind the same `LayaBackend` trait, with Python-parity tests.
- No persistent/offline answer cache file; the in-memory cache makes repeated in-process states
  deterministic, and replay of a new checkpoint needs a recorded answer fixture.
- The model signal remains unpromoted; the Rust port is infrastructure only, not a go-live
  verdict.
