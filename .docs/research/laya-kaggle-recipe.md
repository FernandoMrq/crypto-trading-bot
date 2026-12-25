# Laya H4 v2 runner and Kaggle recipe

How to run what `laya-evaluation.md` (H4 v2) freezes. That section is binding; this file only
gives commands. **Nothing here has been run on real data, the pinned checkpoint or Kaggle.** The
`kaggle` syntax was checked against the local `--help` of CLI 2.2.5 only.

Run the steps in order. Stop at the first failure or unexpected decision. Never overwrite an
earlier file or report: each dataset and each Kaggle attempt gets its own folder.

## 0. Variables

```bash
REPO=<repository root>
CRYPTOBOT=${CRYPTOBOT:-$REPO/target/release/cryptobot}  # release binary; record its sha256
LAYA=~/@me/local-ai-rs/.runtime/qa/laya-vega-20261210/.venv/bin   # Laya 0.6.0
H=/home/fernando/laya-eval
BASE=$H/checkpoints/base
REV=55cf4c4ebb4ebe31b2550e8bdf3bd21b99753851
DEV=cuda                  # or cpu; one value for all 12 score files
SNAPSHOT=<authorized, consistent copy of the data directory>
TO=2027-01-12T00:00:00Z   # the one allowed count retry uses 2027-01-19T00:00:00Z
DATASET=<owner>/laya-h4-fit
KERNEL=<owner>/laya-h4-fit-train
```

## 1. Dataset, JSONL, gate, numeric pass

```bash
cd $REPO
test -z "$(git status --porcelain)"       # clean tree; builder refuses a dirty checkout
cargo build --release -p cryptobot
mkdir -p $H/reports
sha256sum $CRYPTOBOT | tee $H/reports/cryptobot-$(date -u +%Y%m%dT%H%M%SZ).sha256
$CRYPTOBOT dataset build --from 2026-12-22T00:00:00Z --to $TO \
  --data-dir $SNAPSHOT --config-dir $REPO/config \
  --out-dir $H/datasets --runs-dir $H/runs
ID=<dataset id the build printed>
D=$H/datasets/$ID  J=$H/jsonl/$ID  SC=$H/scores/$ID  R=$H/reports/$ID
cd research
test ! -e $J && uv run python laya_dataset.py --dataset $D --out $J
uv run python laya_compare.py gate --dataset $D
test ! -e $R/numeric.json && uv run python laya_compare.py numeric \
  --dataset $D --sidecars $J --out $R/numeric.json
```

- `gate` must say `ready for dry-run`. It exits 0 either way, so read the decision.
- `numeric.json` must say `numeric passed, scores pending`. Anything else means no Laya scoring,
  no upload and no GPU time: the runner and `stage` refuse the report.
- Do not change the Python environment between `numeric` and `compare`: the numeric report hash
  covers the interpreter and library versions, and all 12 score metadata records carry that hash.
- A report whose reason starts with `invalid input` is a harness error, not a data-count failure:
  do not count it as the 2027-01-19 retry trigger. Fix the harness and write a new report file
  (never overwrite the failed report).

## 2. Private base checkpoint (once, needs network)

```bash
$LAYA/hf download convaiinnovations/laya --revision $REV --local-dir $BASE \
  --include rl_agent_config.json --include model.safetensors \
  --include 'tokenizer/*' --include 'encoder/*'
test ! -e $H/checkpoints/base.manifest.json &&
  $LAYA/python laya_runner.py manifest --model-dir $BASE --out $H/checkpoints/base.manifest.json
```

`manifest` checks every file against the commit and etag `hf download` recorded. Keep
`--local-dir`: a copy taken from the Hub cache has no record and is refused.

## 3. Lengths, zero-shot floor, dry-run (local)

```bash
M="--model-dir $BASE --manifest $H/checkpoints/base.manifest.json --jsonl-dir $J"
M="$M --numeric-report $R/numeric.json"
$LAYA/python laya_runner.py plan-lengths $M            # max_len: 640 or 768
for F in 1 2 3; do
  $LAYA/python laya_runner.py score $M --fold $F --model-tag zero_shot \
    --scores-root $SC --device $DEV
done
for F in 1 2 3; do $LAYA/python laya_runner.py dry-run $M --fold $F; done
```

All nine `fold_{1,2,3}_{fit,calibration,valid}` JSONL files and sidecars must be present.
`--device` defaults to `cpu`. Scoring writes nothing if Laya runs on another device, reports no
dtype, or falls back to the CPU even once. Score files are written once.

## 4. Stage and preflight (local)

```bash
S=$H/kaggle/$ID/run1
uv run python kaggle_laya_finetune.py stage --jsonl-dir $J --dataset-id $DATASET \
  --max-len <from plan-lengths> --numeric-report $R/numeric.json \
  --base-manifest $H/checkpoints/base.manifest.json --out $S
pre() { uv run python kaggle_laya_finetune.py preflight --stage $S "$@"; }
pre
```

| Folder | Holds | Uploaded |
|---|---|---|
| `$S/privacy/dataset` | metadata and a placeholder text | first, to create the dataset |
| `$S/privacy/kernel` | same kernel id, no-op script, no GPU, internet or sources | first |
| `$S/dataset` | the three fit JSONL files, `inputs.json`, metadata | after the privacy check |
| `$S/kernel` | the training script and its metadata | after both privacy checks |

Calibration, validation, sidecars and `net_bnb` stay local.

## 5. Prove privacy, then upload and run

Each real upload sits behind `&&` after the check of what Kaggle reports. Keep the chains.

```bash
# a. Placeholder dataset (private by default: never pass --public or -u).
pre && kaggle datasets create -p $S/privacy/dataset -t
kaggle datasets status $DATASET                                   # wait for ready
kaggle datasets metadata $DATASET -p $S/remote/dataset-placeholder &&
  pre --remote-dataset $S/remote/dataset-placeholder/dataset-metadata.json &&
  BEFORE=$(kaggle datasets status $DATASET --format 'json(current_version_number)' | jq -r .current_version_number) &&
  kaggle datasets version -p $S/dataset -m "H4 v2 fit files" -t
# wait until status is ready AND current_version_number > BEFORE before continuing
kaggle datasets metadata $DATASET -p $S/remote/dataset &&
  pre --remote-dataset $S/remote/dataset/dataset-metadata.json

# b. Placeholder kernel under the training kernel's id; --no-run saves it without running.
kaggle kernels push -p $S/privacy/kernel --no-run
kaggle kernels pull $KERNEL -m -p $S/remote/kernel-placeholder &&
  pre --remote-kernel $S/remote/kernel-placeholder/kernel-metadata.json

# c. Both again on the real versions, then push. This push starts the run.
#    First check `kaggle datasets status $DATASET --format json(status,current_version_number)`
#    reports ready and the new version, then:
kaggle datasets metadata $DATASET -p $S/remote/dataset &&
  pre --remote-dataset $S/remote/dataset/dataset-metadata.json \
    --remote-kernel $S/remote/kernel-placeholder/kernel-metadata.json &&
  kaggle kernels push -p $S/kernel -t 32400

# d. Confirm it stayed private.
kaggle kernels pull $KERNEL -m -p $S/remote/kernel &&
  pre --remote-kernel $S/remote/kernel/kernel-metadata.json
```

`preflight` needs `isPrivate: true` for that dataset and `is_private: true` for that kernel; a
missing file or field fails. If a check fails, upload nothing more and look at the Kaggle page.

The kernel installs `laya==0.6.0`, downloads the pinned base and normalises its tokenizer
config the way `manifest` does, then stops before training unless every file hash equals the
local base manifest. It runs folds 1, 2, 3, each from that base, with
`TrainConfig(calib_frac=0, seed=0, epochs=4, micro_batch=4, grad_accum=16, max_len=L)`. One
out-of-memory failure switches to 2x32; anything else stops the run.

**Accelerator and cap.** `kaggle kernels push --help` describes `NvidiaTeslaT4` as GPU T4 x2, so
the session reserves two GPUs. The script sets `CUDA_VISIBLE_DEVICES=0`, so only one T4 trains.
The cap is 9 GPU-hours of wall clock, counting setup and retries; `-t` is a backstop.

## 6. Download and check

```bash
C=$H/checkpoints/$ID/run1
kaggle kernels status $KERNEL                              # wait until it finished
test ! -e $C && kaggle kernels output $KERNEL -p $C
(cd $C && sha256sum -c report.json.sha256)
jq -e '.status == "ok" and .base_sha256 == .inputs.base_files' $C/report.json
diff <(jq -S .inputs $C/report.json) <(jq -S . $S/dataset/inputs.json)
```

## 7. Tuned scoring and comparison (local)

```bash
for F in 1 2 3; do
  W=$H/checkpoints/$ID/fold_$F.manifest.json
  test ! -e $W &&
    $LAYA/python laya_runner.py manifest --model-dir $C/fold_$F \
      --expected $C/fold_$F.manifest.json --out $W &&
    $LAYA/python laya_runner.py score --model-dir $C/fold_$F --manifest $W --jsonl-dir $J \
      --numeric-report $R/numeric.json --fold $F --model-tag tuned \
      --scores-root $SC --device $DEV
done
test ! -e $R/compare.json && uv run python laya_compare.py compare \
  --dataset $D --scores $SC --sidecars $J --out $R/compare.json
```

A tuned checkpoint is accepted only for the fold whose fit file trained it.

## Retry and restage after a failed Kaggle run

Download the output into a new `$C`, then stage a new folder (`run2`) with:

- `--prior-gpu-seconds` = `gpu_seconds` of the last `report.json` (already cumulative);
- `--oom-retry-used` if that report says `oom_retry_used: true`. The run then starts at 2x32
  and has no retry left.

`report.json` and its hash are rewritten before the first attempt and after every attempt. After
a hard kill, add the time of the unfinished attempt to `gpu_seconds`. If no report can be
retrieved, count the whole session and pass `--oom-retry-used`. If the total reaches 32400
seconds, the cap is reached: stop.

The dataset and kernel now exist: skip `datasets create` and start with
`kaggle datasets metadata` and its check, then continue from `datasets version`. Record
`current_version_number` before the version upload and verify with
`kaggle datasets status $DATASET --format 'json(status,current_version_number)'` that the
status is ready and the number increased before pushing the kernel; otherwise a restage can
silently reuse the old inputs. Push with `-t` set to 32400 minus the prior seconds.

## Reading the scores

- `p_win` comes from `Agent.predict_batch`, rounded by Laya to 4 decimals, so 0.0 and 1.0 can
  occur.
- "Raw" means no calibration added here. Laya still applies each checkpoint's own temperature:
  the base ships one, and a `calib_frac=0` fine-tune saves 1.0.
- Each `.scores.meta.json` records the model pin, checkpoint, score and sidecar hashes,
  `max_len`, `device`, `dtype`, `cpu_fallbacks` (always 0), the numeric report hash and, for
  `tuned` only, `fit_sha256`. `max_len`, `device` and `dtype` must be equal in all 12.
