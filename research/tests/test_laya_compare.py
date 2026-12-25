"""Synthetic offline tests for the Laya comparison harness and gate."""

from __future__ import annotations

import hashlib
import json

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq
import pytest
from test_laya_runner import FakeAgent, FakeEncoder, write_checkpoint, write_manifest

import calibration as cal
import laya_compare as lc
import laya_dataset as ld
import laya_runner as runner
import strategy_eval as se
import train_gbt as tg


def test_score_metrics_match_calibration_and_are_cost_aware():
    labels = ["win", "loss", "unsellable", "win"]
    net = [0.10, -0.10, -0.05, 0.20]
    scores = [0.9, 0.1, 0.8, None]
    out = lc.evaluate_scores(labels, net, scores, threshold=0.5, confident=0.8)

    covered = np.array([True, True, True, False])
    p = np.array([0.9, 0.1, 0.8])
    y = np.array([1, 0, 0])
    assert out["rows"] == 4
    assert (out["covered"], out["approved"]) == (3, 2)
    assert out["coverage"] == 0.75
    assert out["abstention_rate"] == 0.25
    assert np.isclose(out["brier"], cal.brier(p, y))
    assert np.isclose(out["log_loss"], cal.log_loss(p, y))
    assert np.isclose(out["ece"], cal.ece(p, y))
    assert out["label_rates_scored"] == {
        "win": 1 / 3,
        "loss": 1 / 3,
        "unsellable": 1 / 3,
    }
    assert out["approved_unsellable_count"] == 1
    assert out["approved_unsellable_rate"] == 0.5
    assert out["confident_wrong"] == 1
    assert out["confident_wrong_counts"]["confident_win_but_not_win"] == 1
    assert np.isclose(out["realized_net_bnb_total"], 0.05)
    assert np.isclose(out["realized_net_bnb_per_buy"], 0.025)
    assert covered.sum() == out["class_counts_scored"]["win"] + 2

    with np.testing.assert_raises(ValueError):
        lc.evaluate_scores(labels, net, [1.5, 0.1, 0.2, None])
    with np.testing.assert_raises(ValueError):
        lc.evaluate_scores(labels, net, [0.5])


def test_injected_predictors_run_on_four_variants_without_any_model():
    fold1 = lc.FoldData(
        fold=1,
        labels=np.array(["win", "loss", "unsellable", "win"], dtype=object),
        net_bnb=np.array([0.1, -0.1, -0.05, 0.2]),
        states=["s0", "s1", "s2", "s3"],
    )
    fold2 = lc.FoldData(
        fold=2,
        labels=np.array(["win", "loss", "win"], dtype=object),
        net_bnb=np.array([0.05, -0.02, 0.03]),
    )
    calls = []

    def predictor(name):
        def run(data):
            calls.append((name, data.fold))
            if name == "zero_shot_floor":
                return [0.5] * len(data.labels)
            if name == "laya_alone":
                return [0.8 if x == "win" else None for x in data.labels]
            if name == "numeric_alone":
                return [0.6 if x == "win" else 0.4 for x in data.labels]
            return [0.7 if x == "win" else 0.3 for x in data.labels]

        return run

    predictors = {name: predictor(name) for name in lc.VARIANTS}
    out = lc.evaluate_folds(
        {1: fold1, 2: fold2},
        predictors,
        win_means={1: 0.15},
        nonwin_means={1: -0.08},
    )
    assert set(out["variants"]) == set(lc.VARIANTS)
    assert set(out["folds"]) == {1, 2}
    assert len(calls) == 8
    for fold in (1, 2):
        for variant in lc.VARIANTS:
            m = out["folds"][fold][variant]
            assert m["fold"] == fold
            assert {"brier", "log_loss", "ece", "coverage", "confident_wrong"} <= set(m)
    assert out["folds"][1]["zero_shot_floor"]["coverage"] == 1.0
    assert out["folds"][1]["laya_alone"]["coverage"] == 0.5
    assert out["folds"][1]["laya_alone"]["confident_wrong"] == 0
    assert np.isclose(
        out["folds"][1]["numeric_alone"]["expected_value_bnb_per_approved"],
        0.6 * 0.15 + 0.4 * -0.08,
    )


@pytest.fixture
def raw_dataset(tmp_path, monkeypatch):
    root = tmp_path / "datasets/fixture"
    root.mkdir(parents=True)
    ids = np.arange(553)
    # Every five rows have two wins. Numeric also buys one loss, tuned veto removes it.
    kind = ids % 5
    labels = np.array(["win", "loss", "unsellable", "win", "loss"])[kind]
    net = np.array([0.1, -0.05, -0.1, 0.1, -0.05])[kind]
    net[200:] *= 2
    manifest = b"fixture"
    sha = hashlib.sha256(manifest).hexdigest()
    (root / "summary.json").write_text(
        json.dumps(
            {
                "dataset_id": root.name,
                "feature_manifest_sha256": sha,
                "embargo_ms": 0,
                "from_ms": ld.H4_START_MS,
                "to_ms": ld.H4_FIRST_END_MS,
            }
        )
    )
    features = pa.table(
        {
            "row_id": ids,
            "pair": [f"p{i}" for i in ids],
            "age_index": ids,
            "decision_ms": ids * 3_600_000,
            "liquidity_bnb": np.full(len(ids), 10.0),
            "age_blocks": np.where(np.isin(kind, [0, 1, 3]), 8.0, 2.0),
        }
    ).replace_schema_metadata(
        {
            b"cryptobot.feature_manifest": manifest,
            b"cryptobot.feature_manifest_sha256": sha.encode(),
        }
    )
    pq.write_table(features, root / "features.parquet")
    pq.write_table(
        pa.table({"row_id": ids, "class": labels, "net_bnb": net}), root / "labels.parquet"
    )
    pq.write_table(
        pa.table(
            {
                "row_id": ids,
                "token_name": ["Name"] * 550 + [None, "\0\n", ""],
                "token_symbol": [None] * len(ids),
            }
        ),
        root / "text.parquet",
    )
    assignments = []
    for f in (1, 2, 3):
        start = 250 + (f - 1) * 100
        assignments.extend((i, f, "train") for i in range(250))
        assignments.extend((i, f, "valid") for i in [*range(start, start + 100), 549 + f])
    cols = zip(*assignments, strict=True)
    pq.write_table(
        pa.table(dict(zip(("row_id", "fold", "role"), cols, strict=True))), root / "folds.parquet"
    )
    assert lc.MIN_ROWS == {"fit": 5000, "calibration": 500, "valid": 1000}
    monkeypatch.setattr(lc, "MIN_ROWS", {"fit": 200, "calibration": 50, "valid": 100})
    monkeypatch.setattr(ld, "_repo_state", lambda: ("a" * 40, False))

    def fit(ds, rows, hp, seed):
        assert rows.tolist() == list(range(200))
        assert hp == se.DEFAULT_HP and seed == 7

    monkeypatch.setattr(tg, "fit", fit)
    monkeypatch.setattr(tg, "positive_scores", lambda model, x: x[:, 1] / 10.0)
    return root


@pytest.fixture
def dataset(raw_dataset, tmp_path):
    ld.build_laya_dataset(raw_dataset, tmp_path / "jsonl")
    return raw_dataset


def test_cli_gate_prints_json(dataset, capsys):
    assert lc.main(["gate", "--dataset", str(dataset)]) == 0
    out = json.loads(capsys.readouterr().out)
    assert out["protocol"] == "H4 v2" and out["decision"] == "ready for dry-run"
    assert out["needed"] == {"fit": 200, "calibration": 50, "valid": 100}
    assert out["trainable_with_text"] == 550
    assert out["excluded"] == {"missing_text": 3, "no_fill": 0, "unknown": 0}
    assert out["folds"]["2"]["valid"]["classes"] == {"win": 40, "loss": 40, "unsellable": 20}
    assert out["descriptive_unique_rows_by_role"] == {
        "fit": 200,
        "calibration": 50,
        "valid": 300,
    }
    with pytest.raises(SystemExit):
        lc.main(["gate", "--dataset", str(dataset), "--min-items", "1"])


@pytest.mark.parametrize("role", ["fit", "calibration", "valid"])
def test_gate_per_role_no_duplicate_or_total_credit(dataset, role):
    splits = ld.h4_splits(dataset)
    ids = splits[2][role]
    ids[-1] = ids[0]
    out = lc._gate(ld.load_dataset(dataset)[0], splits)
    assert out["decision"] == "insufficient data"
    assert out["folds"][2][role]["total"] == len(ids) - 1
    assert f"fold 2 {role}: {len(ids) - 1} < {len(ids)}" in out["failures"]


def test_gate_all_classes_required_in_every_role_and_fold(dataset):
    rows, _ = ld.load_dataset(dataset)
    splits = ld.h4_splits(dataset)
    for fold in lc.FOLDS:
        for role in lc.MIN_ROWS:
            for label in ld.TRAIN_CLASSES:
                ids = [i for i in splits[fold][role] if rows[i].label != label]
                altered = {**splits, fold: {**splits[fold], role: ids}}
                assert f"fold {fold} {role}: missing {label}" in lc._gate(rows, altered)["failures"]
    del splits[3]
    assert lc._gate(rows, splits)["decision"] == "insufficient data"


def test_numeric_safety_matches_rust():
    features = pa.table(
        {
            "liquidity_bnb": [1.0, None, 1.0, 1.0, 1.0, 1.0, 1.1, 1.100000001],
            "age_blocks": [1.0] * 8,
            "optional": [None, 0.0, np.inf, np.nan, 1e100, 11.001, 11.0, 0.0],
        }
    )
    ranges = {"liquidity_bnb": [1, 1], "age_blocks": None, "optional": [0, 10]}
    assert lc._opinion(features, ranges).tolist() == [True] + [False] * 5 + [True, False]
    with pytest.raises(ValueError, match="age_blocks"):
        lc._opinion(features, {"liquidity_bnb": [1, 1]})
    p = np.array([0.49, 0.5, 0.51, 0.9])
    opinion = np.array([True, True, True, False])
    assert lc._numeric_buys(p, opinion, 2, -1).tolist() == [False, True, True, False]
    assert lc._numeric_buys(p, opinion, 1, -1).tolist() == [False, False, True, False]


def test_fit_only_means_ranges_and_calibration(dataset):
    ds = tg.load_dataset(dataset)
    split = ld.h4_splits(dataset)[1]
    features = pq.read_table(dataset / "features.parquet")
    ds.x[200:, 0] = 500
    batch, card = lc._numeric_fold(ds, features, split, 1)
    assert card["win_mean_bnb"] == pytest.approx(0.1)
    assert card["nonwin_mean_bnb"] == pytest.approx(-0.2 / 3)
    assert card["input_ranges"]["liquidity_bnb"] == [10, 10]
    tail = split["calibration"]
    expected = cal.fit_platt(ds.x[tail, 1] / 10.0, (ds.classes[tail] == "win").astype(int))
    assert card["numeric"] == expected.to_json()
    assert batch["buy"].sum() == 61


def test_calibration_rejects_collapse_and_reversal():
    y = np.array(["loss", "win", "loss", "win"])
    for vector in ([0.3] * 4, [0.9, 0.1] * 2):
        with pytest.raises(lc.CollapsedForecast):
            lc._platt(np.array(vector), y, np.array([0.1, 0.9]), "model")


def test_numeric_fallback_before_laya(dataset, tmp_path):
    features = pq.read_table(dataset / "features.parquet")
    pairs = pa.array([f"p{i % 29}" if i >= 250 else f"train{i}" for i in range(len(features))])
    pq.write_table(features.set_column(1, "pair", pairs), dataset / "features.parquet")
    ld.build_laya_dataset(dataset, tmp_path / "jsonl")
    out = lc.compare_dataset(dataset, tmp_path / "absent")
    assert out == lc.numeric_dataset(dataset)
    assert out["decision"] == "insufficient data"
    assert not out["paper_replay_candidate"]
    assert out["fallback_trigger"] == "numeric_buy_pairs_lt_30"
    assert out["numeric_buy_pairs_lt_30"] == [1, 2, 3]
    assert out["pooled"][lc.NUMERIC]["approved"] == 180
    assert out["pooled"][lc.NUMERIC]["buy_pairs"] == 29


def test_constant_numeric_forecasts_trigger_fallback(dataset, tmp_path, monkeypatch):
    monkeypatch.setattr(tg, "positive_scores", lambda model, x: np.full(len(x), 0.5))
    out = lc.compare_dataset(dataset, tmp_path / "absent")
    assert out["decision"] == "insufficient data"
    assert out["fallback_trigger"] == "invalid_or_collapsed_scores"
    assert "constant" in out["reasons"][0]


def test_policy_abstentions_preserve_paired_forecasts(dataset, tmp_path, monkeypatch):
    monkeypatch.setattr(lc, "_opinion", lambda features, ranges: np.zeros(len(features), bool))
    out = lc.compare_dataset(dataset, tmp_path / "absent")
    metrics = out["pooled"][lc.NUMERIC]
    assert metrics["policy_abstentions"] == metrics["covered"] == 300
    assert metrics["approved"] == 0 and metrics["coverage"] == 1
    assert out["fallback_trigger"] == "numeric_buy_pairs_lt_30"


def test_zero_buys_and_no_forecasts():
    out = lc.evaluate_scores(["win"], [0.1], [None])
    assert out["coverage"] == out["approved"] == out["realized_net_bnb_total"] == 0
    assert out["realized_net_bnb_per_buy"] is None


def test_score_join_exact_identity_and_schema(tmp_path):
    identity = {"dataset_id": "d", "fold": 1, "role": "valid"}
    path = tmp_path / "scores.jsonl"
    a = {**identity, "row_id": 3, "state_sha256": "a", "p_win": 0}
    b = {**identity, "row_id": 5, "state_sha256": "b", "p_win": 1}

    def load(records):
        path.write_text("".join(json.dumps(r) + "\n" for r in records))
        return lc._load_scores(path, identity, {3: "a", 5: "b"})

    assert load([b, a]).tolist() == [0, 1]
    path.write_text(json.dumps(a)[:-1] + ', "p_win": 1}\n')
    with pytest.raises(lc.InvalidInput, match="duplicate JSON key"):
        lc._load_scores(path, identity, {3: "a"})
    for records in ([a], [a, b, a], [b, a, {**a, "row_id": 9}]):
        with pytest.raises(ValueError, match="missing|duplicate|extra"):
            load(records)
    for key, value in (
        ("dataset_id", "other"),
        ("role", "fit"),
        ("fold", 2),
        ("fold", True),
        ("row_id", 7),
        ("row_id", 3.0),
        ("state_sha256", "bad"),
        ("label", "win"),
        ("net_bnb", 1),
        ("class", "loss"),
    ):
        with pytest.raises(ValueError, match="identity|schema|row_id|state_sha256"):
            load([{**a, key: value}, b])
    for p in (None, "0.1", False, 1.01, -0.001, np.nan, np.inf):
        with pytest.raises(lc.InvalidInput, match="p_win"):
            load([{**a, "p_win": p}, b])


def test_veto_only_removes_buys_below_half():
    buy = np.array([True, True, True, False, True])
    out = lc.veto_mask(buy, [None, 0.5, 0.4999, 0.99, 0.9])
    assert out.tolist() == [True, True, False, False, True]


def test_paired_bootstrap_uses_whole_pairs():
    pairs = ["p", "q", "p"]
    deltas = [10, 1, -8]
    result = lc.paired_bootstrap(pairs, deltas)
    assert result == lc.paired_bootstrap(pairs, deltas)
    assert result["seed"] == 0 and result["resamples"] == 2000
    assert result["estimate"] == 3 and result["pairs"] == 2
    assert result["ci95"] == [2, 4]
    assert lc.paired_bootstrap(pairs, [10, 1, -12])["ci95"][0] < 0


@pytest.fixture
def metrics():
    numeric = {
        "approved": 60,
        "buy_pairs": 60,
        "realized_net_bnb_total": 6.0,
        "realized_net_bnb_per_buy": 0.1,
        "approved_unsellable_count": 2,
        "approved_unsellable_rate": 2 / 60,
        "coverage": 1.0,
    }
    veto = {
        **numeric,
        "approved": 30,
        "buy_pairs": 30,
        "realized_net_bnb_total": 9.0,
        "realized_net_bnb_per_buy": 0.3,
        "approved_unsellable_count": 1,
    }
    return {
        fold: {
            lc.NUMERIC: numeric.copy(),
            lc.VETO: veto.copy(),
            "zero_shot_floor": numeric.copy(),
            "laya_alone": veto.copy(),
        }
        for fold in lc.FOLDS
    }


def test_promotion_requires_joint_improvement_and_complete_forecasts(metrics):
    bootstrap = {"ci95": [1, 2]}
    metrics[3][lc.VETO]["realized_net_bnb_total"] = 6.0
    out = lc.promotion_check(metrics, bootstrap)
    assert out["paper_replay_candidate"] and out["improved_folds"] == [1, 2]
    metrics[1][lc.VETO]["realized_net_bnb_per_buy"] = 0.1
    assert lc.promotion_check(metrics, bootstrap)["decision"] == "not promoted"
    del metrics[2]["laya_alone"]
    assert lc.promotion_check(metrics, bootstrap)["decision"] == "insufficient data"


@pytest.mark.parametrize(
    "key,value",
    [
        ("approved", 29),
        ("buy_pairs", 29),
        ("approved_unsellable_count", 3),
        ("approved_unsellable_rate", 0.04),
        ("realized_net_bnb_total", -18),
    ],
)
def test_promotion_guard_in_any_fold(metrics, key, value):
    metrics[3][lc.VETO][key] = value
    out = lc.promotion_check(metrics, {"ci95": [1, 2]})
    assert out["decision"] == "not promoted" and not out["paper_replay_candidate"]


def test_bootstrap_bound_must_be_strictly_positive(metrics):
    for lower in (-1, 0):
        out = lc.promotion_check(metrics, {"ci95": [lower, 2]})
        assert not out["paper_replay_candidate"]


def test_insufficient_numeric_pairs_or_no_veto_buys(metrics):
    metrics[1][lc.NUMERIC]["buy_pairs"] = 29
    assert lc.promotion_check(metrics, {"ci95": [1, 2]})["decision"] == "insufficient data"
    metrics[1][lc.NUMERIC]["buy_pairs"] = 30
    metrics[1][lc.VETO].update(approved=0, buy_pairs=0, realized_net_bnb_per_buy=None)
    assert lc.promotion_check(metrics, {"ci95": [1, 2]})["decision"] == "not promoted"


def write_scores(dataset, root, numeric_path=None):
    sidecars = root / "jsonl"
    if numeric_path is None:
        numeric_path = root / "numeric.json"
        numeric_path.write_bytes(lc._report_bytes(lc.numeric_dataset(dataset)))
    numeric_hash = ld.sha256(numeric_path)
    for fold in lc.FOLDS:
        for role in ("calibration", "valid"):
            stem = f"fold_{fold}_{role}"
            identity = {"dataset_id": dataset.name, "fold": fold, "role": role}
            sidecar = sidecars / f"{stem}.sidecar.json"
            entries = json.loads(sidecar.read_bytes())["rows"]
            for model in ("zero_shot", "tuned"):
                path = root / "scores" / model / f"{stem}.scores.jsonl"
                path.parent.mkdir(parents=True, exist_ok=True)
                with path.open("w") as stream:
                    for entry in reversed(entries):
                        score = {k: entry[k] for k in (*identity, "row_id", "state_sha256")}
                        p = 0.7 if entry["label"] == "win" else 0.6
                        if role == "valid" and entry["label"] == "unsellable":
                            p = 0.7
                        score["p_win"] = p if model == "tuned" else 0.5
                        stream.write(json.dumps(score) + "\n")
                meta = {
                    **identity,
                    **lc.LAYA_PIN,
                    "model_tag": model,
                    "rows": len(entries),
                    "checkpoint_sha256": {"weights": (str(fold) if model == "tuned" else "a") * 64},
                    "scores_sha256": ld.sha256(path),
                    "sidecar_sha256": ld.sha256(sidecar),
                    "numeric_report_sha256": numeric_hash,
                    "jsonl_sha256": ld.sha256(sidecars / f"{stem}.jsonl"),
                    "max_len": 640,
                    "device": "cuda",
                    "dtype": "float32",
                    "cpu_fallbacks": 0,
                }
                if model == "tuned":
                    meta["fit_sha256"] = ld.sha256(sidecars / f"fold_{fold}_fit.jsonl")
                path.with_suffix(".meta.json").write_text(json.dumps(meta))


def test_compare_cli_paired_metrics_and_full_stream_bypass(dataset, tmp_path, capsys, monkeypatch):
    monkeypatch.setattr(ld, "_repo_state", lambda: ("b" * 40, True))
    numeric_path = tmp_path / "numeric.json"
    assert lc.main(["numeric", "--dataset", str(dataset), "--out", str(numeric_path)]) == 0
    numeric = json.loads(numeric_path.read_bytes())
    assert "evaluation_repo_commit" not in numeric and "evaluation_repo_dirty" not in numeric
    capsys.readouterr()
    write_scores(dataset, tmp_path, numeric_path)
    scores = tmp_path / "scores"
    path = tmp_path / "reports" / "report.json"
    assert (
        lc.main(["compare", "--dataset", str(dataset), "--scores", str(scores), "--out", str(path)])
        == 0
    )
    report = json.loads(path.read_text())
    assert json.loads(capsys.readouterr().out)["decision"] == report["decision"]
    assert report["decision"] == "paper replay candidate"
    assert report["numeric_report_sha256"] == ld.sha256(numeric_path)
    assert report["evaluation_repo_commit"] == "b" * 40
    assert report["evaluation_repo_dirty"] is True
    assert report["paper_replay_candidate"] and report["protocol"] == "H4 v2"
    assert report["dataset_id"] == dataset.name
    assert report["checkpoints"]["tuned/fold_1"] == {"weights": "1" * 64}
    assert report["calibration"]["1"]["tuned"]["a"] > 0
    assert report["calibration"]["1"]["numeric"]["a"] > 0
    assert report["bootstrap"]["estimate"] == pytest.approx(6)
    assert report["bootstrap"]["ci95"][0] > 0
    pooled = report["pooled"]
    assert set(pooled) == set(lc.VARIANTS)
    assert pooled["zero_shot_floor"]["brier"] == pytest.approx(0.25)
    numeric, veto = pooled[lc.NUMERIC], pooled[lc.VETO]
    assert numeric["approved"] == 180 and veto["approved"] == 120
    assert numeric["realized_net_bnb_total"] == pytest.approx(18)
    assert veto["realized_net_bnb_total"] == pytest.approx(24)
    for key in ("brier", "log_loss", "ece", "base_rate", "confident_wrong", "coverage"):
        assert numeric[key] == veto[key]
    masks = report["action_masks"]["1"]
    assert masks["zero_shot_buy"] == [True] * 100 + [False]
    assert masks["laya_buy"][:5] == [True, False, True, True, False]
    for name, count, net in (("laya_alone", 180, 12), ("zero_shot_floor", 300, 0)):
        assert pooled[name]["approved"] == count
        assert pooled[name]["approved_unsellable_count"] == 60
        assert pooled[name]["realized_net_bnb_total"] == pytest.approx(net)
    assert len(report["file_sha256"]) == 5 + 1 + 18 + 24
    assert report["run_manifest_sha256"] == ld.sha256(tmp_path / "jsonl/manifest.json")
    assert report["action_masks"]["1"]["veto"][:5] == [True, False, False, True, False]
    sensitivity = report["sensitivity"]
    assert not sensitivity["promotion_input"] and "Rust" in sensitivity["policy"]
    assert sensitivity["pooled"]["missing_text_rows"] == 3
    assert sensitivity["pooled"]["bypassed_numeric_buys"] == 2
    assert sensitivity["pooled"][lc.VETO]["approved"] == 122


def test_recipe_builder_numeric_runner_compare(raw_dataset, tmp_path, monkeypatch):
    class TunedAgent(FakeAgent):
        def predict_batch(self, states, questions, max_len):
            index = int(states[0].split("age_index=")[1].split(";")[0])
            self.p_win = 0.7 if index % 5 in (0, 3) else 0.6
            return super().predict_batch(states, questions, max_len)

    dataset_id = raw_dataset.name
    corpus = tmp_path / "jsonl" / dataset_id
    scores = tmp_path / "scores" / dataset_id
    reports = tmp_path / "reports" / dataset_id
    numeric = reports / "numeric.json"
    comparison = reports / "compare.json"
    ld.build_laya_dataset(raw_dataset, corpus)
    assert_harness_failure(lc.numeric_dataset(raw_dataset), "manifest.json")
    args = ["--dataset", str(raw_dataset), "--sidecars", str(corpus)]
    assert lc.main(["numeric", *args, "--out", str(numeric)]) == 0
    numeric_hash = ld.sha256(numeric)

    base = write_checkpoint(tmp_path / "base")
    manifest = write_manifest(tmp_path / "base.json", base)
    monkeypatch.setattr(runner, "LayaEncoder", FakeEncoder)
    monkeypatch.setattr(
        runner, "load_agent", lambda model, device: FakeAgent() if model == base else TunedAgent()
    )
    for fold in lc.FOLDS:
        tuned = write_checkpoint(tmp_path / f"tuned_{fold}")
        (tuned / "model.safetensors").write_text(f"weights for fold {fold}")
        tuned_manifest = write_manifest(
            tmp_path / f"tuned_{fold}.json",
            tuned,
            fold=fold,
            fit_sha256=ld.sha256(corpus / f"fold_{fold}_fit.jsonl"),
        )
        for tag, model, path in (("zero_shot", base, manifest), ("tuned", tuned, tuned_manifest)):
            for output in runner.score_fold(corpus, model, path, fold, tag, scores, numeric):
                meta = json.loads(output.with_suffix(".meta.json").read_bytes())
                assert meta["numeric_report_sha256"] == numeric_hash

    assert lc.main(["compare", *args, "--scores", str(scores), "--out", str(comparison)]) == 0
    report = json.loads(comparison.read_bytes())
    assert report["numeric_report_sha256"] == numeric_hash
    assert report["decision"] == "paper replay candidate"


def test_compare_rejects_corrupt_sidecar_and_missing_scores(dataset, tmp_path):
    write_scores(dataset, tmp_path)
    scores = tmp_path / "scores"
    (scores / "tuned" / "fold_3_valid.scores.jsonl").unlink()
    out = lc.compare_dataset(dataset, scores)
    assert out["decision"] == "insufficient data" and not out["paper_replay_candidate"]
    assert "fold_3_valid" in out["reasons"][0]
    score = scores / "tuned" / "fold_1_valid.scores.jsonl"
    score.write_text(" " + score.read_text())
    out = lc.compare_dataset(dataset, scores)
    assert "scores.meta.json" in out["reasons"][0]
    sidecar = tmp_path / "jsonl" / "fold_1_valid.sidecar.json"
    data = json.loads(sidecar.read_text())
    data["rows"][0]["state_sha256"] = "wrong"
    sidecar.write_text(json.dumps(data))
    out = lc.compare_dataset(dataset, scores)
    assert "identity mismatch" in out["reasons"][0]
    assert out["decision"] == "insufficient data"


def assert_harness_failure(out, reason):
    assert out["decision"] == "insufficient data"
    assert not out["paper_replay_candidate"] and out["fallback_trigger"] is None
    assert reason in out["reasons"][0]


@pytest.mark.parametrize("command", ["numeric", "compare"])
def test_report_cli_refuses_overwrite(command, dataset, tmp_path, capsys):
    path = tmp_path / "report.json"
    args = [command, "--dataset", str(dataset), "--out", str(path)]
    if command == "compare":
        args += ["--scores", str(tmp_path / "scores")]
    assert lc.main(args) == 0
    data = path.read_bytes()
    report = json.loads(data)
    assert report["run_manifest"] == json.loads((tmp_path / "jsonl/manifest.json").read_bytes())
    assert report["dataset_id"] == dataset.name and report["protocol"] == "H4 v2"
    assert report["gate"]["decision"] == "ready for dry-run"
    assert report["gate"]["failures"] == report["numeric_buy_pairs_lt_30"] == []
    assert report["fallback_trigger"] is None and not report["paper_replay_candidate"]
    assert report["pooled"][lc.NUMERIC]["buy_pairs"] == 180
    if command == "numeric":
        assert report["decision"] == "numeric passed, scores pending"
        assert report["reasons"] == []
        assert set(report["folds"]["1"]) == {lc.NUMERIC}
        assert report["calibration"]["1"]["numeric"]["a"] > 0
        assert "buy" in report["action_masks"]["1"] and "sensitivity" in report
    else:
        assert_harness_failure(report, "numeric passed")
    with pytest.raises(SystemExit) as exc:
        lc.main(args)
    assert exc.value.code and "overwrite" in capsys.readouterr().err
    assert path.read_bytes() == data


def test_gate_stops_before_numeric(dataset, tmp_path, monkeypatch):
    monkeypatch.setitem(lc.MIN_ROWS, "fit", 201)
    monkeypatch.setattr(tg, "fit", lambda *args: pytest.fail("gate failed"))
    report = lc.numeric_dataset(dataset)
    assert report == lc.compare_dataset(dataset, tmp_path / "scores")
    assert report["gate"]["failures"] == report["reasons"]
    assert_harness_failure(report, "200 < 201")


def test_numeric_needs_only_the_manifest_in_the_corpus_directory(dataset, tmp_path):
    corpus = tmp_path / "custom"
    corpus.mkdir()
    (tmp_path / "jsonl/manifest.json").rename(corpus / "manifest.json")
    assert lc.numeric_dataset(dataset, corpus)["decision"] == "numeric passed, scores pending"
    summary = dataset / "summary.json"
    summary.write_bytes(summary.read_bytes() + b"\n")
    assert_harness_failure(lc.numeric_dataset(dataset, corpus), "input_sha256")


@pytest.mark.parametrize(
    "field",
    [
        "input_sha256",
        "config_sha256",
        "range",
        "repo_dirty",
        "repo_commit",
        "dataset_id",
        "protocol",
        "files",
        "created_utc",
        "missing",
    ],
)
def test_bad_manifest_stops_both_commands(dataset, tmp_path, field):
    path = tmp_path / "jsonl/manifest.json"
    manifest = json.loads(path.read_bytes())
    if field == "missing":
        path.unlink()
    else:
        if isinstance(manifest[field], dict):
            key = next(iter(manifest[field]))
            manifest[field][key] = 1 if field == "range" else "0" * 64
        else:
            manifest[field] = True if field == "repo_dirty" else "wrong"
        path.write_text(json.dumps(manifest))
    out = lc.numeric_dataset(dataset)
    assert out == lc.compare_dataset(dataset, tmp_path / "scores")
    assert_harness_failure(out, "manifest.json")


def test_matching_unfrozen_summary_and_manifest_stop_both_commands(dataset, tmp_path):
    path = tmp_path / "jsonl/manifest.json"
    manifest = json.loads(path.read_bytes())
    summary = dataset / "summary.json"
    data = json.loads(summary.read_bytes())
    data["to_ms"] = manifest["range"]["to_ms"] = 1799712000001
    summary.write_text(json.dumps(data))
    manifest["input_sha256"]["summary.json"] = ld.sha256(summary)
    path.write_text(json.dumps(manifest))

    out = lc.numeric_dataset(dataset)
    assert out == lc.compare_dataset(dataset, tmp_path / "scores")
    assert_harness_failure(out, "frozen range")


@pytest.mark.parametrize(
    "file",
    [
        "scores/zero_shot/fold_3_valid.scores.meta.json",
        "scores/tuned/fold_1_calibration.scores.meta.json",
        "jsonl/fold_2_fit.sidecar.json",
        "jsonl/fold_1_fit.jsonl",
    ],
)
def test_missing_provenance(dataset, tmp_path, file):
    write_scores(dataset, tmp_path)
    path = tmp_path / file
    path.unlink()
    assert_harness_failure(lc.compare_dataset(dataset, tmp_path / "scores"), path.name)


@pytest.mark.parametrize(
    "field,value",
    [
        ("fit_sha256", None),
        ("fit_sha256", "b" * 64),
        ("device", "cpu"),
        ("dtype", "fp16"),
        ("cpu_fallbacks", 1),
        ("cpu_fallbacks", False),
        ("max_len", 768),
        ("max_len", 500),
        ("checkpoint_sha256", {}),
        ("checkpoint_sha256", {"weights": "bad"}),
        ("checkpoint_sha256", {"weights": "b" * 64}),
        ("model_revision", "bad"),
        ("numeric_report_sha256", "0" * 64),
        ("jsonl_sha256", "0" * 64),
        ("numeric_report_sha256", None),
        ("jsonl_sha256", None),
        ("rows", 0),
        ("unknown", True),
    ],
)
def test_invalid_meta(dataset, tmp_path, field, value):
    write_scores(dataset, tmp_path)
    path = tmp_path / "scores/tuned/fold_2_valid.scores.meta.json"
    meta = json.loads(path.read_bytes())
    if value is None:
        del meta[field]
    else:
        meta[field] = value
    path.write_text(json.dumps(meta))
    assert_harness_failure(lc.compare_dataset(dataset, tmp_path / "scores"), path.name)


@pytest.mark.parametrize("field", ["numeric_report_sha256", "jsonl_sha256"])
def test_missing_hash_in_all_metas(dataset, tmp_path, field):
    write_scores(dataset, tmp_path)
    scores = tmp_path / "scores"
    paths = list(scores.glob("*/*.meta.json"))
    assert len(paths) == 12
    for path in paths:
        meta = json.loads(path.read_bytes())
        del meta[field]
        path.write_text(json.dumps(meta))
    assert_harness_failure(lc.compare_dataset(dataset, scores), field)


def test_tuned_checkpoint_must_differ_from_base(dataset, tmp_path):
    write_scores(dataset, tmp_path)
    scores = tmp_path / "scores"
    for path in (scores / "tuned").glob("fold_3_*.meta.json"):
        meta = json.loads(path.read_bytes())
        meta["checkpoint_sha256"] = {"weights": "a" * 64}
        path.write_text(json.dumps(meta))
    assert_harness_failure(lc.compare_dataset(dataset, scores), "checkpoint")


def test_floor_checkpoint_must_match_across_folds(dataset, tmp_path):
    write_scores(dataset, tmp_path)
    for path in (tmp_path / "scores/zero_shot").glob("fold_3_*.meta.json"):
        meta = json.loads(path.read_bytes())
        meta["checkpoint_sha256"] = {"weights": "b" * 64}
        path.write_text(json.dumps(meta))
    assert_harness_failure(lc.compare_dataset(dataset, tmp_path / "scores"), "checkpoint")


@pytest.mark.parametrize("problem", ["state", "row", "garbage", "valid", "calibration", "extra"])
def test_corrupt_corpus(dataset, tmp_path, problem):
    write_scores(dataset, tmp_path)
    role = problem if problem in ("valid", "calibration") else "fit"
    root = tmp_path / "jsonl"
    path = root / f"fold_1_{role}.jsonl"
    sidecar = path.with_suffix(".sidecar.json")
    data = json.loads(sidecar.read_bytes())
    if problem in ("state", "extra"):
        content = path.read_text()
        if problem == "state":
            content = content.replace("token_name=Name", "token_name=Other")
        else:
            content += content.splitlines(keepends=True)[0]
        path.write_text(content)
        data["jsonl_sha256"] = ld.sha256(path)
        sidecar.write_text(json.dumps(data))
        manifest = json.loads((root / "manifest.json").read_bytes())
        manifest["folds"]["1"]["fit"].update(
            jsonl_sha256=data["jsonl_sha256"], sidecar_sha256=ld.sha256(sidecar)
        )
        (root / "manifest.json").write_text(json.dumps(manifest))
        for meta in (tmp_path / "scores/tuned").glob("fold_1_*.meta.json"):
            meta.write_text(
                json.dumps({**json.loads(meta.read_bytes()), "fit_sha256": data["jsonl_sha256"]})
            )
    elif problem == "row":
        data["rows"][0] = data["rows"][1]
        sidecar.write_text(json.dumps(data))
    else:
        path.write_text("garbage")
    assert_harness_failure(lc.compare_dataset(dataset, tmp_path / "scores"), path.stem)


@pytest.mark.parametrize("p", ["bad", 0.4, "reverse"])
def test_malformed_scores_vs_tuned_collapse(dataset, tmp_path, p):
    write_scores(dataset, tmp_path)
    path = tmp_path / "scores/tuned/fold_1_calibration.scores.jsonl"
    records = [json.loads(line) for line in path.read_text().splitlines()]
    for row in records:
        row["p_win"] = 1 - row["p_win"] if p == "reverse" else p
    path.write_text("".join(json.dumps(row) + "\n" for row in records))
    meta = path.with_suffix(".meta.json")
    meta.write_text(json.dumps({**json.loads(meta.read_bytes()), "scores_sha256": ld.sha256(path)}))
    out = lc.compare_dataset(dataset, tmp_path / "scores")
    if p == "bad":
        assert_harness_failure(out, "p_win")
    else:
        assert out["decision"] == "insufficient data"
        assert out["fallback_trigger"] == "invalid_or_collapsed_scores"


@pytest.mark.parametrize("invalid", [np.inf, np.nan])
def test_nonfinite_fit_input_is_a_harness_error(dataset, tmp_path, invalid):
    path = dataset / "features.parquet"
    table = pq.read_table(path)
    column = table["age_blocks"].to_pylist()
    column[0] = invalid
    pq.write_table(table.set_column(5, "age_blocks", pa.array(column)), path)
    ld.build_laya_dataset(dataset, tmp_path / "jsonl")
    assert_harness_failure(lc.compare_dataset(dataset, tmp_path / "scores"), "nonfinite fit")
