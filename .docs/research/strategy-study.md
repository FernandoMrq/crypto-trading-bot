# Strategy study: survival, flow and smart-money hypotheses with Laya

Date: 2026-12-21. Status: **protocol written before new features or models**; outcomes are
recorded in `.docs/research/strategy-evaluation.md` and `.docs/research/laya-evaluation.md`.

## Sources

Repository evidence: `.docs/research/model-card.md` (39-feature baseline, small dataset,
snapshots/klines missing), `.docs/research/laya-evaluation.md` (insufficient data gate),
`config/features.toml`, `config/labels.toml`, `config/strategies.toml`, `config/risk.toml`.

Study notes (second-brain vault):

- `instagram/comment_stack_and_i_ll_send_you_the_complete_jev_opus_5_5_al_2026_10_26_57ed6b16.md`
  — component split: research/coding/backtests, structured decision/signal/confidence,
  deterministic risk engine (sizing, limits, stop-loss, execution safeguards); AI never owns risk.
- `instagram/comment_ai_to_get_the_link_and_the_full_list_of_free_ai_reso_2026_10_07_fb308d1d.md`
  — smart-money flow/wallet x-ray framing and structured verdicts from token/wallet feeds.
- `instagram/video_by_githubsignals_2026_09_20_fc2fee40.md` — verify feeds against on-chain
  receipts before trusting "smart money" activity.
- `instagram/google_lanca_gemini_decision_2_modelo_de_decisao_mais_rapido_2026_12_17_6672a83f.md`
  — generative vs decision models, probability outputs per fixed option.
- `instagram/video_by_raycfu_2026_08_31_4d84c62e.md` — different strategies for different
  market regimes; the examples are illustrative, not validated trading edges.
- `30-Resources/instagram/video_by_aipagedaily_2026_09_01_eddbff34.md` — high simulated win
  rates are only as good as simulation assumptions and are not evidence.

External research context: arXiv 2602.14860 (Pump.fun launch mechanics), 2608.20271 (catching
the rug), 2610.10149 (bait-and-trap/HoneyCheck), 2603.13830 (BSC wash trading), 2502.10512
(DEX manipulation). These motivate features and screens; they are not proof on our sample.

## Three strategy families and Laya's role

1. **Survival filter (anti-honeypot).** Reject tokens before entry when the snapshot says
   selling is unsafe or expensive: `sellable != yes`, missing/stale snapshot, worst tax >
   500 bps, LP burn below 5,000 bps, or pool depth below the risk floor. This is a veto
   screen, not a return forecast.
2. **Flow velocity and buyer quality.** New-pair flow features measure how trading develops
   before the decision. Existing window counts/volumes describe speed; the new features
   describe average clip size, repeat participation and concentration (possible insiders or
   wash trading versus broad organic demand).
3. **Smart-money/wash suspicion.** High buyer concentration (`buyer_hhi`,
   `largest_buyer_share`) or repeated wallets (`repeat_buyer_share`) can mark either informed
   accumulation or wash/rug prep. The study tests whether these features improve calibrated
   probabilities and net EV; it does not assume a direction. All swaps are already filtered
   from factory/pair receipts (`bsc_pairs.rs`), so a "buyer" is the swap `to` address.
4. **Laya as decision model / advisor.** Laya reads point-in-time token text (name, symbol)
   plus a compact rendered state and emits a fixed-label probability/verdict. In this plan
   it is only evaluated offline. If promoted, it may be a feature or veto; it never widens
   risk limits and never approves a trade the numeric model/risk engine rejected.

### Why Jev and Gemini Decision 2 stay offline benchmarks only

Jev and Gemini Decision 2 are hosted/third-party models from the notes, with external
availability, pricing, latency and non-reproducible revisions. They cannot be a dependency
of the deterministic bot, tests, or a trading decision path. They remain optional offline
benchmark references only, never imported by runtime or tests. Laya is local and
deterministic (local server/fine-tuned checkpoint) and therefore the only candidate model
evaluated for promotion here.

## New feature specifications (slice `flow-and-buyer-features`)

All are point-in-time features in `crates/core/src/features/new_pair.rs`, computed from
swaps delivered at or before the decision clock, with version 1 in the manifest.

| Feature | Formula | Manifest inputs | Missing (`None`) when |
|---|---|---|---|
| `avg_buy_bnb_since_creation` | `sum(q_in_bnb for buys since creation) / buy_count` | `"Swap events since creation, buyer = \`to\`, buy count and buy BNB volume"` | no buys (count 0), incomplete swap history, delivered pair-data gap covering life, stale pair data, stale/missing quote direction |
| `repeat_buyer_share` | `count(buyer with >=2 buys) / unique_buyer_count` | `"Swap events since creation, buyer = \`to\`, buy counts per buyer"` | no buyers (unique 0), incomplete swap history, gap, stale pair data |
| `buyer_hhi` | `sum over buyers (buyer_buy_bnb / total_buy_bnb)^2` | `"Swap events since creation, buyer = \`to\`, buy BNB volume per buyer"` | no buys/total volume 0, incomplete swap history, gap, stale pair data |

Buy BNB volume is `amount_in` on the WBNB quote side, converted with 18 decimals (same rule
as `buy_volume_bnb_*`); buyers are `PairEventKind::Swap { to }` lowercased. Swaps after the
decision clock are never visible to `Context`; existing window/truncation-invariance and
leakage tests remain mandatory. Formula failures must return missing, never zero.

## Evaluation protocol (slices `strategy-evaluation`, `laya-evaluation`)

Dataset: `config/features.toml` decision ages 2/5/15/60 min, `config/labels.toml` horizon and
3 walk-forward folds with embargo; labels `win`, `loss`, `unsellable`, with `no_fill` and
`unknown` excluded from training/evaluation and counted separately. Locked holdout is never
opened by these slices.

Per fold and variant report:

- Brier, log loss, ECE (calibration reliability), base-rate reference;
- per-class rates/confusion (`win`, `loss`, `unsellable`), `unsellable` buy share;
- expected value net of costs from `labels.net_bnb`; mean net BNB per buy and total net on
  selected/approved rows; coverage and abstention;
- confident-wrong count (high predicted win probability with `loss`/`unsellable`).

Rules: validation rows are never used for training or calibration (reuse `train_gbt.py`
calibration scheme: out-of-sample choice of Platt/isotonic on the training/first half,
evaluate only held-out); a candidate is supported only if it beats the comparison on the
pre-registered metric in the **majority of folds** and does not worsen unsellable buys.
Ties or missing classes are `not supported`; insufficient rows/snapshot features are
`insufficient data`, never an edge. All results are labelled offline evidence, not a
tradable verdict. Holdout is unlocked at most once and only after this protocol is fixed.

### Hypotheses and falsifiable metrics

| ID | Hypothesis | Metric / decision rule | Tested by |
|---|---|---|---|
| H1 survival | Snapshot veto screen reduces unsellable buys and improves net vs approve-all/baseline without killing all eligible rows | eligible rows, unsellable share and mean net BNB on approved rows vs baseline in majority folds; supported only if unsellable share drops and net does not fall; missing snapshots -> insufficient data | `strategy-evaluation` |
| H2 flow velocity | Faster/earlier buy activity improves calibrated win probability/net beyond liquidity/age baseline | per-fold Brier/log loss and net EV of baseline + flow/buyer features vs baseline; supported if better in majority folds | `flow-and-buyer-features` (feature delivery), `strategy-evaluation` |
| H3 buyer quality / wash | `avg_buy_bnb_since_creation`, `repeat_buyer_share`, `buyer_hhi` add signal or veto value beyond baseline features | same majority-fold Brier/EV/net rule; feature coefficients/importance and calibration reported; no majority gain -> not supported | `flow-and-buyer-features`, `strategy-evaluation` |
| H4 Laya | Laya's text/state score adds value over the numeric model or as a veto | gate >=5,000 trainable items with text before fine-tune; compare zero-shot floor, Laya alone, numeric alone, numeric + Laya score feature; promoted only if combined beats numeric alone on Brier and net result in majority of folds and does not increase `unsellable` buys | `laya-dataset`, `laya-evaluation` |

### Laya gate and evaluation sequence

1. Build fold-aware JSONL with `research/laya_dataset.py`; token name/symbol are untrusted
   text (control chars stripped, length capped) and `expected` is `win|loss|unsellable`.
2. Count trainable items with text. If `< 5,000`: record `insufficient data` in
   `.docs/research/laya-evaluation.md` and stop; do not run `laya-train`.
3. If the gate passes: measure zero-shot `english` as floor; run `laya-train --dry-run` and
   record checkpoint revision/calibration report; fine-tune on the local 6 GB GPU if it fits,
   otherwise free Kaggle 2xT4; evaluate on the same folds.
4. Compare the four variants with injectable predictors in `research/laya_compare.py`;
   promote only under the rule above; otherwise `not promoted`. Laya can only be a feature or
   veto, never widen risk or approve a rejected trade.

## Out of scope

- Rust port of strategies or Laya into `crates/model`, `crates/strategies`, `crates/bot`,
  `laya-rust`/ONNX — deferred to the operator question in the last slice; no port code here.
- Live trading, keys, signing, changing risk limits, new chains/DEXes, or new runtime Python
  dependencies.
- Jev/Gemini Decision 2 runtime integration or mandatory benchmarks.

## H4 v2 amendment (prospective, frozen 2026-12-25)

Before any new look/training, H4 v1 is preserved above and H4 v2 is recorded in full in
`.docs/research/laya-evaluation.md` ("H4 v2 prospective protocol"). Key binding changes:
start `2026-12-22T00:00Z`; first exclusive end `2027-01-12T00:00Z` at 02:00Z (one allowed
retry `2027-01-19T00:00Z` if counts fail, same start, then stop; never move cutoffs for
late execution or performance); durable private artifacts under `/home/fernando/laya-eval/`;
original 3 walk-forward folds with per-fold 20% calibration tail; 31-minute embargo and pair
purges at both boundaries; each fold requires all 3 classes and >=5,000 fit, >=500
calibration and >=1,000 validation rows after purges (total descriptive only); text-eligible
rows require sanitized name or symbol, placeholder only for missing field; no retrospective
text. All variants share row IDs; report full-stream numeric missing-text-bypass sensitivity.
Numeric baseline first; Laya pinned 0.6.0 commit `55cf4c4...`, max_len 640 (768 only on
pre-scoring overflow), no truncation, fit-only tuning, Platt on calibration tail, private
Kaggle T4 cap 9 GPU-hours (one OOM retry 2x32, no paid compute, no freeze-encoder). Variants:
`numeric_alone`, `zero_shot_floor`, `laya_alone`, `numeric_with_laya_veto`; promotion only
for veto with retention of >=50% numeric buys and >=30 distinct bought pairs per fold, no
worse unsellable count/share, strictly better net/buy and total in the same >=2/3 folds,
positive pooled net and positive paired 95% bootstrap CI lower bound (2,000 pair resamples,
seed 0); paper replay candidate only. `numeric_plus_laya_feature` is deferred to a separate
future study with purged forward inner OOF scores; no feature verdict transfers. Gemini
Decision 2 becomes an allowed exploratory offline fallback under the exact triggers, data
terms, caps (30M input tokens/$3 equivalent, 3 hours) and protocol in `laya-evaluation.md`,
only when verified access exists; no new spend. Frozen config hashes are recorded in
`laya-evaluation.md`; no training, upload, new look or threshold search on 2026-12-25.

Implementation landed the same day in `research/{laya_dataset,laya_compare,laya_runner,
kaggle_laya_finetune}.py` with commands in `.docs/research/laya-kaggle-recipe.md`; two
read-only Opus reviews and final fixes closed the audit findings before any look (306 research
tests pass). The first gate is scheduled for 2027-01-12 02:00 UTC; the 2027-01-19 02:00 UTC
retry is conditional on a count-only failure. No real H4 v2 look, scoring, training, upload or
Kaggle run occurred on 2026-12-25.
