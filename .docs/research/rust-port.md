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
  include the checkpoint revision and threshold.

## Safety and evidence

- Tests cover Python-parity state formatting, cache hits and per-revision keys, timeout and
  failure fallback, threshold edge, numeric hold never approved by Laya, point-in-time state
  contents and paper CLI model status/compare wiring.
- No risk limit was changed; Laya can only veto and no live code path is involved.
- Offline evaluations remain: Laya `insufficient data` (gate 6/5,000 trainable items with text)
  and strategy overall `insufficient data`; no promotion is claimed.

## Not done yet / next steps

- No `laya-rust`/ONNX backend adapter or promoted checkpoint is wired: there is no fine-tuned
  checkpoint or Python parity fixture to validate against, and the Laya gate has not passed.
  A `LayaBackend` implementation (in-process ONNX via `laya-onnx` once a checkpoint exists, or a
  local HTTP adapter) plus bot config/CLI flags (`--laya-dir`, revision, timeout, veto threshold)
  is the next slice once that checkpoint or an explicit backend choice is available.
- No persistent/offline answer cache file; the in-memory cache makes repeated in-process states
  deterministic, and replay of a new checkpoint needs a recorded answer fixture.
- The model signal remains unpromoted; the Rust port is infrastructure only, not a go-live
  verdict.
