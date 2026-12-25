# Laya readiness audit

Date: 2026-12-24. Scope: tools, harness and protocol only. No model was trained or scored, the
real dataset was not rebuilt, and no live service, store or `/mnt/dados` file was touched.

**Verdict: not ready to produce a promotion verdict, even if the gate passes today.** The gate,
the JSONL builder and `laya-train --dry-run` work. What is missing is the code between them and
the promotion rule, and five protocol gaps need a decision first (G1 to G5).

Labels used below: **verified** = run or read during this audit; **calculated** = arithmetic from
verified numbers; **unverified** = not run, may fail.

## 1. Tools on this machine

| Item | State | Evidence |
|---|---|---|
| `laya*` commands on `PATH` | Missing | `which` finds none; they exist only inside the two virtualenvs below |
| `$LAYA_CPU` = `~/@me/docker-scripts/laya/.venv/bin` | Laya 0.4.6, torch 2.15.0+cpu | `laya`, `laya-train`, `laya-evals` `--help` work |
| `$LAYA_GPU` = `~/@me/local-ai-rs/.runtime/qa/laya-vega-20261210/.venv/bin` | Laya 0.6.0, torch 2.15.0+cu132, sees the GPU | `torch.cuda.is_available()` is true; `laya-train --dry-run` works. It is another project's QA folder, so it may disappear |
| `laya-serve` | Installed in both, **does not start** | `ModuleNotFoundError: No module named 'uvicorn'` (the `serve` extra is missing) |
| Source fork `~/@me/laya-fork` | Present, version 0.4.27, no `models/` folder | Includes the `laya-rust` library; not used by this repository |
| Base weights for training (`model.safetensors`) | **Not found** on the root filesystem | `/mnt/dados` was not searched. The Hub copy is public, 843 MB for `english` |
| ONNX exports in `~/@me/docker-scripts/laya/artifacts` | `english`, `multilingual`, `typed-decisions` | `english` is **not** the stock model: its manifest says base + LoRA `restraint-w6-soup-b05e1` |
| Service on port 8000 | Running, CPU, another project's Rust `laya-server` | It has `/predict` but **no `/v1/systemone`** (G5) |
| Cryptobot fine-tuned checkpoint | None found | The local LoRA checkpoints belong to other projects |
| Kaggle CLI 2.2.5 | Logged in, 30.00 h of GPU quota left this week | `kaggle quota`, `kaggle kernels list --mine` |

Hardware: Ryzen 7 5700X3D (16 threads), 62 GiB RAM (42 available), 390 GB free on `/`, GTX 1660
SUPER with 6,144 MiB (5,603 free).

### Local GPU or Kaggle?

- **Zero-shot scoring:** Kaggle is not needed. The ONNX export is 1.7 GB in fp32, and the
  machine's own notes record about 1.6 GB of VRAM for one model.
- **Default full fine-tune: does not fit in 6 GB (calculated).** `laya-train` loads about 421 M
  parameters in fp32 and uses AdamW. Weights, gradients and two optimizer moments need
  4 x 1.685 GB = 6,428 MiB, before any activation. Use Kaggle.
- **`--freeze-encoder`** trains only the heads and should fit locally. Unverified, and a
  different experiment from the full fine-tune.
- **`laya-train` uses one device.** It has no multi-GPU option, so Kaggle's second T4 stays idle
  unless a separate distributed script is used.
- **fp16 on GTX 16xx is slower than fp32** according to Laya's docs, and the CLI has no switch
  for it (`amp=False` exists only in Python).

## 2. Harness status

| Part | State |
|---|---|
| `laya_dataset.py` | Works. Its JSONL is accepted by `laya-train` and `laya-evals validate` with nothing skipped |
| `laya_compare.py gate` | Works, but always exits 0; read `decision`, not the exit code |
| `evaluate_folds`, `promotion_check` | Work as functions on synthetic numbers. **No command runs them** |
| Predictors for the four variants | **Missing.** Only test fakes exist |
| `crates/model/src/laya.rs` | Read only. Veto-only, and failures become `NoOpinion`. Cargo tests were not run |

### Gaps to close before a verdict

**G1. The state does not fit the model.** `english` has a 512-token budget, and the question
leaves 447 tokens for the state. With the 42 features from `config/features.toml`, all 228
synthetic states overflowed (median 559 tokens). The tail is cut silently, so Laya never sees
the last market features, and `--dry-run` does not report it.
- `max_len=640` removed all truncation in the same test.
- Dropping the pair address and using 3 significant digits did not (median 497).
- Real rows will differ in length; repeat the count on the real JSONL.
- The zero-shot run must use the same budget. `laya-evals run` has no `--max-len`.

**G2. The gate does not check the folds.** `gate_dataset` counts the whole dataset, while
`laya-evaluation.md` asks for 5,000 items in the training folds. Folds are walk-forward, so fold 1
trains on roughly the first quarter of the rows. Text only exists since the snapshot collector
started, so fold 1 may have almost none after the total passes 5,000. The builder already prints
`with_text` per fold and role; use that.

**G3. The JSONL mixes in rows without text.** The builder keeps every trainable row and writes
`<missing>` for the name. On the last recorded dataset, 3,205 of 3,211 trainable rows had no text.
Decide whether to train and compare on text rows only.

**G4. The promoted variant is not the deployed one.** The rule tests Laya's score as an extra
**feature** of the numeric model. The Rust port uses it as a **veto** at 0.5. A promotion would
not validate the veto. Add a fifth variant, `numeric_with_laya_veto`, or port the feature form.
- Only 19% of the recorded trainable rows are wins (618 of 3,211), so a calibrated score rarely
  reaches 0.5 and the default veto could block almost everything.
- The feature form also needs out-of-fold Laya scores for the training rows. Scoring rows Laya was
  trained on leaks labels. The protocol does not cover this, and it adds fine-tunes.

**G5. The documented server URL cannot work today.** The runbook gives
`--laya-url http://127.0.0.1:8000`, and the bot then calls `/v1/systemone`. The service there has
no such route (404 on GET, absent from its route table). Every call would become `NoOpinion`, so
the run would be numeric-only while its identity names a Laya revision.
- `--laya-revision` is typed by the operator and never checked against the server.

Smaller points:

- **Dry-run does not record what the protocol expects.** It never loads weights, so it reports
  item counts and planned updates, not a checkpoint revision or calibration. Take the revision from
  the `laya-evals run` report and calibration from `train_report.json` after the fine-tune.
- **The promotion rule ignores coverage.** Brier uses only scored rows, so a variant that abstains
  on hard rows can look better. There is also no minimum number of buys.
- **Calibration may leak across ages.** Laya holds out random items, not pairs, so one pair's 2,
  5, 15 and 60 minute rows can land on both sides.
- **Expected value** uses validation outcomes unless `win_means` and `nonwin_means` from training
  are passed.
- **No row id in the JSONL.** Join scores by line order, which is ascending `row_id` among
  trainable rows in that fold and role.
- **Output paths are undefined.** This audit proposes `<out>/{jsonl,zero-shot,checkpoints}` outside
  the repository.

## 3. Next steps

```bash
LAYA_CPU=~/@me/docker-scripts/laya/.venv/bin
LAYA_GPU=~/@me/local-ai-rs/.runtime/qa/laya-vega-20261210/.venv/bin
```

### Step 1: gate (verified on synthetic data)

```bash
cd research
uv run python laya_compare.py gate --dataset <dataset dir>
uv run python laya_dataset.py --dataset <dataset dir> --out <out>/jsonl
```

- **`insufficient data`:** update the numbers in `laya-evaluation.md`, keep collecting, stop.
- **`ready for dry-run`:** check `with_text` for every fold (G2). If any training fold is short,
  treat it as `insufficient data`.

### Step 2: settle G1 to G4, then write the missing code

One small script is needed: read Laya's per-row `win` probabilities, join them with labels and
`net_bnb`, build the numeric variants, then call `evaluate_folds` and `promotion_check`. Reuse
`strategy_eval.py`, which already calibrates on training rows only. Fix the rules before looking
at any score.

### Step 3: dry-run (verified with a local copy of the tokenizer and config)

```bash
$LAYA_GPU/laya-train --data <out>/jsonl/fold_1_train.jsonl \
  --eval <out>/jsonl/fold_1_valid.jsonl --base <checkpoint dir> --dry-run
```

Use a private checkpoint copy: loading can rewrite `tokenizer_config.json` in place. With
`--base english` the command downloads the weights first; offline, it fails.

### Step 4: zero-shot floor (unverified; downloads 843 MB)

```bash
$LAYA_GPU/laya-evals run --model english \
  --revision 55cf4c4ebb4ebe31b2550e8bdf3bd21b99753851 --device cuda \
  --json <out>/zero-shot/fold_1.json <out>/jsonl/fold_1_valid.jsonl
```

- That revision is the one pinned inside Laya 0.4.6 and it exists on the Hub. The Hub default is
  now `ed6524f5...`; pick one and use it for the fine-tune too.
- Do not use the service on port 8000 as the floor: its `english` carries another project's LoRA.
- This form runs at 512 tokens, so it needs G1 settled. The report's `cases` hold each full answer.
- Estimate: about 0.36 s per row on this CPU (from the machine's own notes), so roughly 25 minutes
  for 4,000 validation rows.

### Step 5: fine-tune, once per fold (unverified; Kaggle)

```bash
laya-train --data fold_1_train.jsonl --eval fold_1_valid.jsonl \
  --base <pinned checkpoint dir> --max-len 640 --seed 0 --out checkpoints/fold_1
```

- **Runs:** at least 3, plus the out-of-fold runs if the feature form stays (G4).
- **Time:** unknown for this data. Laya's docs quote 4 to 6 minutes for 6,000 decisions and 4 to 5
  hours for about 30,000 questions on 2xT4, which do not scale together. Time fold 1 first.
- **Local reference:** five recent LoRA runs for other projects took 17 minutes to 4.5 hours each.
- **Blockers:** no Kaggle notebook exists for this dataset. Uploading the JSONL sends project data
  to Kaggle, so it needs the owner's approval and a private dataset.

### Step 6: compare (does not exist yet)

`laya_compare.py` has only the `gate` command. The rule already coded is: `promoted` when
`numeric_plus_laya_feature` beats `numeric_alone` on both Brier and realized net per buy in more
than half of the folds, with no more approved `unsellable` buys in total. Otherwise it is
`not promoted`, or `insufficient data` if either variant is missing.

## 4. Risks and no-go

Before the gate passes, do not:

- run a fine-tune, or lower `--min-items` to get past the gate;
- count `no_fill`, `unknown` or `<missing>` rows as text.

Before a promotion, do not:

- pass `--laya-url` in a run used as evidence, or export or wire any checkpoint into the bot;
- treat the port 8000 service, its LoRA or a zero-shot score as an evaluated model;
- open the locked holdout, or tune thresholds on validation rows.

Never, promoted or not: let Laya approve a trade the numeric model or risk engine rejected, widen a
risk limit, or justify real money.

**Is the promotion rule testable now?** The function is: its unit tests pass. The decision is not:
there are no Laya scores, no predictors, no command that runs it, and G4 means a pass would not
cover the veto that the bot actually uses.

## 5. Checks run

| Check | Result |
|---|---|
| `uv run pytest tests/test_laya_compare.py tests/test_laya_dataset.py -q` | 10 passed |
| `uv run ruff check` on the two scripts and their tests | No issues |
| Gate and JSONL build on a synthetic dataset (400 rows, 42 features, 3 folds) | Both exit 0; six JSONL files |
| `laya-train --dry-run` on that JSONL, Laya 0.4.6 and 0.6.0 | Works; 75 training items read, none skipped |
| `laya-evals validate` on that JSONL | Exit 0, 76 examples |
| Token count with the `english` tokenizer | 228 of 228 truncated at 512, 0 of 228 at 640 |
| `laya-serve --help` in both environments | Fails, `uvicorn` missing |
| GET on port 8000: `/health`, `/v1/systemone`, `/predict` | 200, 404, 405 |
| Cargo tests, model scoring, training, real dataset | Not run |

## H4 v2 resolutions (prospective, 2026-12-25)

The owner accepted the audit and delegated the protocol decisions. The full frozen H4 v2
contract is recorded in `.docs/research/laya-evaluation.md`; H4 v1 and the readiness audit
above are preserved. Resolutions for the five gaps:

- **G1 token budget/state**: keep all 42 features, Rust state and QUESTION; count real
  encoded lengths with `common.state_room`; use `max_len=640` globally, raise to 768 only on
  pre-scoring overflow, stop on unsupported/any truncation; verify longest state forward;
  score floor and tuned through `Agent.predict_batch(max_len=...)`; skip `laya-evals`.
- **G2 gate scope/split**: original 3 walk-forward folds; per-fold train split into earlier
  80% fit and latest 20% calibration (time ties kept together); 31-minute embargo and pair
  purge on earlier side at fit|calibration and train|validation boundaries; each fold after
  purges needs all 3 classes and >=5,000 fit, >=500 calibration, >=1,000 validation rows;
  total counts descriptive only; no repeated role counting.
- **G3 text rows/IDs**: eligible = sanitized `token_name` or `token_symbol` present;
  `<missing>` only placeholder for missing field; no retrospective text; sidecar identity
  `(dataset_id, fold, role, row_id, state_sha256)`; all variants same IDs; full-stream numeric
  missing-text-bypass sensitivity reported and Rust's calling Laya with both fields missing
  flagged. Schedule: range starts 2026-12-22T00:00Z; first end 2027-01-12T00:00Z at 02:00Z;
  only retry 2027-01-19T00:00Z if counts fail; durable private `/home/fernando/laya-eval/`.
- **G4 variants/promotion**: `numeric_alone`, `zero_shot_floor`, `laya_alone`,
  `numeric_with_laya_veto`; veto removes numeric buys iff calibrated p(win)<0.5 and
  NoOpinion passes; numeric forecast unchanged/separate action mask; 100% valid forecasts on
  eligible text IDs and identity/hash/probability checks; per fold retain >=50% numeric buys
  and >=30 distinct bought pairs, no worse unsellable count/share; strictly improve net/buy
  AND total in same >=2/3 folds; pooled net positive and positive paired 95% bootstrap CI
  lower bound for pooled total delta (2,000 resamples by pair, seed 0); paper replay
  candidate only; `numeric_plus_laya_feature` deferred to a future OOF study.
- **G5 server/runtime**: never repair port 8000; offline harness and local runner only;
  `laya-serve`/bot changes deferred until a promoted checkpoint requires later
  `POST /v1/systemone` revision, preprocessing, calibration and decision-parity proof. Do not
  claim any runtime parity from this offline work.

Gemini Decision 2 is now an allowed exploratory offline fallback only under the triggers,
terms, request format, safeguards and caps (30M input tokens/$3 equivalent, 3 hours) recorded
in `laya-evaluation.md`; verify access/quota/privacy terms before any call, no new spend, no
runtime integration, no real money. No training, upload, new look or threshold search on
2026-12-25.

**H4 v2 implementation (2026-12-25, pre-look):** landed `laya_dataset.py` (per-fold H4 split,
JSONL/sidecars, frozen range/config/input/run manifest), `laya_compare.py` (`gate`, `numeric`,
`compare`; mandatory provenance, numeric-first, standalone diagnostic masks, veto promotion,
pair bootstrap, fallback separation), `laya_runner.py` (length plan, dry-run, scoring with
device/dtype/no-CPU-fallback checks), `kaggle_laya_finetune.py` and
`.docs/research/laya-kaggle-recipe.md` (private fit-only staging, base/numeric proof, privacy
placeholders first, persistent single OOM retry, 9 h cap). Two read-only Opus reviews and a
final fix pass (frozen date-range enforcement, clean-tree build and recorded evaluation repo
state, mandatory metadata/fit hashes, distinct tuned checkpoint, committed end-to-end synthetic
test) close the audit findings; 306 research tests and the Rust flow pass. Pre-look interpretations are in
`laya-evaluation.md`. No real dataset look, Laya scoring, dry-run, training, upload or Kaggle
run happened on 2026-12-25; the pinned private base checkpoint is downloaded to
`/home/fernando/laya-eval/checkpoints/base` and verified by `laya_runner.py manifest` (manifest
sha256 `85ee7375...`), and real-tokenizer synthetic length planning measured room 575 at
`max_len=640` / 703 at 768 (head 192, positions 8192); real model forward, GPU memory,
fine-tuning and Kaggle/recipe live behaviour remain unverified. The first H4 v2 gate is
scheduled for 2027-01-12 02:00 UTC, with the single
count-failure retry at 2027-01-19 02:00 UTC only; artifacts stay under
`/home/fernando/laya-eval/`.

### Real forward smoke (2026-12-25, synthetic state only)

Infrastructure check only, not an H4 look or score: no dataset row, count, label, sealed
data or H4 artifact was read or written, and there was no training, Kaggle call or upload.
The pinned base checkpoint at `/home/fernando/laya-eval/checkpoints/base` was loaded with
Laya 0.6.0 as `Agent(..., device="cuda:0")` and run on a synthetic 42-feature state with fake
token metadata. Report:
`/home/fernando/laya-eval/reports/laya-forward-smoke-20261225T181935Z-1.json`
(sha256 `3d2810ae52514db8a2428ff112de64134da5502cbe939f47c29353ec7814b1d6`).

| Check | Result |
|---|---|
| Checkpoint manifest | verified before and after; 5 files unchanged |
| Device / dtype / fallback | `cuda:0`, `torch.float16`, 0 CPU fallbacks before and after |
| Synthetic state | 515 tokens; room at `max_len=640` is 575; input 580; no truncation/drop |
| Load / forward | loaded in 2.44 s; 4 forwards: first 1.286 s, then 0.924-0.925 s (median 0.925 s) |
| Output | `p_win` 0.2403 on all 4 forwards; synthetic only, not a performance result |
| GPU memory | after load 1.685 GB allocated / 1.799 GB reserved; peak 2.427 GB allocated / 2.653 GB reserved on the 6,144 MiB GTX 1660 SUPER |
| Model warning | Laya warns the base ships invalid temperatures and clamps `choice:11+` 0.10058 to 0.5 ("uncalibrated"); recorded, no config change |

Result: real forward works locally and fits the 6 GB GPU comfortably for inference. Full
fine-tune still does not fit locally (about 6.4 GB before activations), and zero-shot
scoring, fine-tuning, Kaggle upload/training and the live recipe remain unverified; the H4
v2 schedule is unchanged.
