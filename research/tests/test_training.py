"""Synthetic-data tests: calibration, time-order guards, export round trip, reproducibility."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path

import numpy as np
import onnxruntime as ort
import pyarrow as pa
import pyarrow.parquet as pq
import pytest

import calibration as cal
import train_gbt as tg

FEATURES = ["age_blocks", "liquidity_bnb", "buys_60s", "unique_buyers"]
MANIFEST = "quote_token=0xabc\n" + "".join(f"{n}|1|test\n" for n in FEATURES)
EMBARGO_MS = 1_000


def write_dataset(path: Path, rows: int = 1500, *, shuffle: bool = False, interleave: bool = False):
    """A dataset in the layout `cryptobot dataset build` writes, with a learnable signal."""
    rng = np.random.default_rng(3)
    path.mkdir(parents=True, exist_ok=True)
    decision = np.arange(rows, dtype=np.int64) * 10_000
    x = rng.normal(size=(rows, 4))
    x[:, 0] = np.abs(x[:, 0]) * 100
    x[:, 1] = np.abs(x[:, 1]) * 5
    x[rng.random(x.shape) < 0.1] = np.nan
    score = np.nan_to_num(x[:, 2]) + 0.5 * np.nan_to_num(x[:, 3]) + rng.normal(size=rows)
    classes = np.where(score > 0.8, "win", np.where(score > -0.3, "loss", "unsellable")).astype(
        object
    )
    classes[rng.random(rows) < 0.5] = "no_fill"
    classes[-20:] = "unknown"
    net = np.where(classes == "win", 0.003, np.where(classes == "loss", -0.004, -0.01))
    net[classes == "no_fill"] = 0.0
    order = rng.permutation(rows) if shuffle else np.arange(rows)
    cols = {"row_id": np.arange(rows), "pair": [f"p{i}" for i in range(rows)]}
    cols |= {"age_index": np.zeros(rows, dtype=np.int32), "decision_ms": decision[order]}
    cols |= {n: x[order, i] for i, n in enumerate(FEATURES)}
    sha = hashlib.sha256(MANIFEST.encode()).hexdigest()
    meta = {
        b"cryptobot.feature_manifest": MANIFEST.encode(),
        b"cryptobot.feature_manifest_sha256": sha.encode(),
    }
    pq.write_table(pa.table(cols).replace_schema_metadata(meta), path / "features.parquet")
    pq.write_table(
        pa.table(
            {
                "row_id": np.arange(rows),
                "class": list(classes[order]),
                "net_bnb": net[order],
                "horizon_ms": decision[order],
            }
        ),
        path / "labels.parquet",
    )
    roles = []
    for fold, valid_from in ((1, rows // 2), (2, 3 * rows // 4)):
        start = valid_from * 10_000
        for i in range(rows - 20):
            t = decision[order][i]
            if interleave and i % 2:
                roles.append((i, fold, "valid"))
            elif t <= start - EMBARGO_MS:
                roles.append((i, fold, "train"))
            elif start <= t < start + rows // 4 * 10_000:
                roles.append((i, fold, "valid"))
    pq.write_table(
        pa.table(
            {
                "row_id": [r[0] for r in roles],
                "fold": pa.array([r[1] for r in roles], pa.int32()),
                "role": [r[2] for r in roles],
            }
        ),
        path / "folds.parquet",
    )
    (path / "summary.json").write_text(
        json.dumps(
            {"dataset_id": "d" * 64, "feature_manifest_sha256": sha, "embargo_ms": EMBARGO_MS}
        )
    )
    return path


def test_calibration_lowers_calibration_error():
    rng = np.random.default_rng(0)
    truth = rng.uniform(size=4000)
    y = (rng.uniform(size=4000) < truth).astype(int)
    score = truth**3  # ranks perfectly, but the numbers are not probabilities
    fit_on, test_on = slice(0, 2000), slice(2000, 4000)
    calibrator, selection = cal.choose_calibrator(score[fit_on], y[fit_on])
    before = cal.ece(score[test_on], y[test_on])
    after = cal.ece(calibrator.apply(score[test_on]), y[test_on])
    assert after < before / 2
    assert selection["chosen"] in ("platt", "isotonic")


def test_isotonic_apply_matches_the_exported_breakpoints():
    p, y = np.linspace(0, 1, 200), (np.linspace(0, 1, 200) > 0.5).astype(int)
    c = cal.fit_isotonic(p, y)
    assert np.allclose(c.apply(p), np.interp(p, c.to_json()["x"], c.to_json()["y"]))


def test_shuffled_time_dataset_is_rejected(tmp_path):
    with pytest.raises(tg.DatasetError, match="time order"):
        tg.load_dataset(write_dataset(tmp_path / "d", shuffle=True))


def test_random_split_is_rejected(tmp_path):
    with pytest.raises(tg.DatasetError, match="embargo"):
        tg.load_dataset(write_dataset(tmp_path / "d", interleave=True))


def test_manifest_mismatch_is_rejected(tmp_path):
    path = write_dataset(tmp_path / "d")
    summary = json.loads((path / "summary.json").read_text())
    summary["feature_manifest_sha256"] = "0" * 64
    (path / "summary.json").write_text(json.dumps(summary))
    with pytest.raises(tg.DatasetError, match="manifest"):
        tg.load_dataset(path)


def test_training_excludes_no_fill_and_unknown_and_reports_counts(tmp_path, monkeypatch):
    monkeypatch.setattr(tg, "GRID", tg.GRID[:1])
    ds = tg.load_dataset(write_dataset(tmp_path / "d"))
    report = tg.train(ds, tmp_path / "out", seed=1)
    assert report["unknown_rows_excluded"] == 20
    for fold in report["folds"]:
        train = fold["class_counts"]["train"]
        assert train["no_fill"] > 0
        assert fold["trained_on_rows"] == train["win"] + train["loss"] + train["unsellable"]
        assert fold["evaluation"]["brier_calibrated"] < fold["evaluation"]["brier_base_rate_only"]


def test_export_round_trips_through_onnx(tmp_path, monkeypatch):
    monkeypatch.setattr(tg, "GRID", tg.GRID[:1])
    ds = tg.load_dataset(write_dataset(tmp_path / "d"))
    report = tg.train(ds, tmp_path / "out", seed=1)
    fold_dir = tmp_path / "out" / ("d" * 12) / "fold_1"
    card = json.loads((fold_dir / "model.json").read_text())
    blob = (fold_dir / "model.onnx").read_bytes()
    assert hashlib.sha256(blob).hexdigest() == card["onnx_sha256"]
    assert card["features"] == FEATURES
    assert card["feature_manifest_sha256"] == ds.manifest_sha256
    assert card["calibration"]["kind"] in ("platt", "isotonic")
    assert set(card) >= {"seed", "library_versions", "thresholds", "input_range", "dataset_id"}
    session = ort.InferenceSession(blob)
    out = session.run(None, {"features": ds.x[:50]})[1][:, 1]
    assert out.shape == (50,) and np.all((out >= 0) & (out <= 1))
    assert report["folds"][0]["onnx_vs_lightgbm_max_abs_diff"] < tg.ONNX_TOLERANCE


def test_same_seed_and_dataset_give_identical_metrics_and_model(tmp_path, monkeypatch):
    monkeypatch.setattr(tg, "GRID", tg.GRID[:2])
    ds = tg.load_dataset(write_dataset(tmp_path / "d"))
    a = tg.train(ds, tmp_path / "a", seed=5)
    b = tg.train(ds, tmp_path / "b", seed=5)
    assert a == b
    onnx_a = (tmp_path / "a" / ("d" * 12) / "fold_2" / "model.onnx").read_bytes()
    onnx_b = (tmp_path / "b" / ("d" * 12) / "fold_2" / "model.onnx").read_bytes()
    assert onnx_a == onnx_b


def test_progress_lines_count_every_attempt_and_fold_without_changing_the_result(
    tmp_path, monkeypatch, capsys
):
    monkeypatch.setattr(tg, "GRID", tg.GRID[:2])
    data = write_dataset(tmp_path / "d")
    outputs, stderr = [], []
    for out, flag in ((tmp_path / "quiet", []), (tmp_path / "loud", ["--progress"])):
        argv = ["train_gbt.py", "train", "--dataset", str(data), "--out", str(out), *flag]
        monkeypatch.setattr("sys.argv", argv)
        tg.main()
        captured = capsys.readouterr()
        files = {p.relative_to(out): p.read_bytes() for p in out.rglob("*") if p.is_file()}
        outputs.append((captured.out, files))
        stderr.append(captured.err)
    assert outputs[0] == outputs[1]
    assert '"step"' not in stderr[0]
    lines = [json.loads(x) for x in stderr[1].splitlines() if x.startswith('{"step":')]
    assert [(x["step"], x["steps"], x["done"], x["total"]) for x in lines] == [
        (1, 2, 1, 4),
        (1, 2, 2, 4),
        (2, 2, 3, 4),
        (2, 2, 4, 4),
    ]
    assert all(x["error"] > 0 for x in lines[:2]) and all("error" not in x for x in lines[2:])


def test_fixture_is_reproducible_and_calibrations_apply(tmp_path):
    tg.make_fixture(tmp_path / "x")
    tg.make_fixture(tmp_path / "y")
    for name in ("model.onnx", "model.json", "parity.json"):
        assert (tmp_path / "x" / name).read_bytes() == (tmp_path / "y" / name).read_bytes()
    parity = json.loads((tmp_path / "x" / "parity.json").read_text())
    assert len(parity["inputs"]) == len(parity["raw_onnxruntime"]) == 40
    assert set(parity["calibrations"]) == {"platt", "isotonic"}
