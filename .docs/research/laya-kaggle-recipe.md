# Laya H4 v2 runner and Kaggle recipe

How to run what `laya-evaluation.md` (H4 v2) freezes. That section is binding; this file only
gives commands. Nothing here has touched real data, the pinned checkpoint or Kaggle.

```bash
LAYA=~/@me/local-ai-rs/.runtime/qa/laya-vega-20261210/.venv/bin   # Laya 0.6.0
H=/home/fernando/laya-eval
BASE=$H/checkpoints/base
REV=55cf4c4ebb4ebe31b2550e8bdf3bd21b99753851
cd research
```

## 1. Private base checkpoint (once, needs network)

```bash
hf download convaiinnovations/laya --revision $REV --local-dir $BASE \
  --include rl_agent_config.json --include model.safetensors \
  --include 'tokenizer/*' --include 'encoder/*'
$LAYA/python laya_runner.py manifest --model-dir $BASE --out $H/checkpoints/base.manifest.json
```

`manifest` checks every file against the commit and etag `hf download` recorded. Keep
`--local-dir`: a copy taken from the Hub cache has no record and is refused.

## 2. Lengths, dry-run and zero-shot floor (local)

```bash
M="--model-dir $BASE --manifest $H/checkpoints/base.manifest.json --jsonl-dir $H/jsonl"
$LAYA/python laya_runner.py plan-lengths $M            # max_len: 640 or 768
$LAYA/python laya_runner.py dry-run $M --fold 1        # repeat for folds 2 and 3
$LAYA/python laya_runner.py score $M --fold 1 --model-tag zero_shot \
  --scores-root $H/scores --device cuda                # repeat for folds 2 and 3
```

All nine `fold_{1,2,3}_{fit,calibration,valid}` JSONL files and sidecars must be present.
Score files are written once.

## 3. Kaggle fine-tune

The upload holds `fold_{1,2,3}_fit.jsonl` (states, question, fit labels), `inputs.json` and the
dataset metadata. Calibration, validation, sidecars and `net_bnb` stay local.

```bash
S=$H/kaggle/run1
uv run python kaggle_laya_finetune.py stage --jsonl-dir $H/jsonl \
  --dataset-id <owner>/laya-h4-fit --max-len <from plan-lengths> --out $S
kaggle datasets create -p $S/dataset                   # private: never pass --public
kaggle datasets metadata <owner>/laya-h4-fit -p $S/remote-dataset
uv run python kaggle_laya_finetune.py preflight --stage $S \
  --remote-dataset $S/remote-dataset/dataset-metadata.json
kaggle kernels push -p $S/kernel                       # starts the run
kaggle kernels pull <owner>/laya-h4-fit-train -m -p $S/remote-kernel
uv run python kaggle_laya_finetune.py preflight --stage $S \
  --remote-kernel $S/remote-kernel/kernel-metadata.json
```

Stop if a `preflight` fails. Kaggle installs `laya==0.6.0` and downloads the pinned base, so the
notebook has internet on. It runs folds 1, 2, 3 on one T4, each from that base, with
`TrainConfig(calib_frac=0, seed=0, epochs=4, micro_batch=4, grad_accum=16, max_len=L)`. One
out-of-memory failure switches to 2x32; anything else stops the run. The 9 GPU-hour cap includes
setup. After a failed run, stage a new folder with `--prior-gpu-seconds` set to the
`gpu_seconds` of its `report.json`.

## 4. Tuned scoring (local)

```bash
kaggle kernels output <owner>/laya-h4-fit-train -p $H/checkpoints/kaggle
(cd $H/checkpoints/kaggle && sha256sum -c report.json.sha256)
$LAYA/python laya_runner.py manifest --model-dir $H/checkpoints/kaggle/fold_1 \
  --expected $H/checkpoints/kaggle/fold_1.manifest.json \
  --out $H/checkpoints/fold_1.manifest.json
$LAYA/python laya_runner.py score --model-dir $H/checkpoints/kaggle/fold_1 \
  --manifest $H/checkpoints/fold_1.manifest.json --jsonl-dir $H/jsonl --fold 1 \
  --model-tag tuned --scores-root $H/scores --device cuda   # repeat per fold
```

A tuned checkpoint is accepted only for the fold whose fit file trained it.

## Reading the scores

- `p_win` comes from `Agent.predict_batch`, rounded by Laya to 4 decimals, so 0.0 and 1.0 can
  occur.
- "Raw" means no calibration added here. Laya still applies each checkpoint's own temperature:
  the base ships one, and a `calib_frac=0` fine-tune saves 1.0. Both are recorded in
  `.scores.meta.json`.
