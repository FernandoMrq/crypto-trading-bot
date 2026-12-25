"""Synthetic offline tests for the Laya comparison harness and gate."""

from __future__ import annotations

import hashlib
import json

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq
import pytest

import calibration as cal
import laya_compare as lc
import laya_dataset as ld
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
def dataset(tmp_path, monkeypatch):
    root = tmp_path / "fixture"
    root.mkdir()
    ids = np.arange(8503)
    # Every five rows have two wins. Numeric also buys one loss, tuned veto removes it.
    kind = ids % 5
    labels = np.array(["win", "loss", "unsellable", "win", "loss"])[kind]
    net = np.array([0.1, -0.05, -0.1, 0.1, -0.05])[kind]
    net[5000:] *= 2
    manifest = b"fixture"
    sha = hashlib.sha256(manifest).hexdigest()
    (root / "summary.json").write_text(
        json.dumps(
            {
                "dataset_id": root.name,
                "feature_manifest_sha256": sha,
                "embargo_ms": 0,
            }
        )
    )
    features = pa.table(
        {
            "row_id": ids,
            "pair": [f"p{i}" for i in ids],
            "age_index": ids,
            "decision_ms": ids * 1000,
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
                "token_name": ["Name"] * 8500 + [None, "\0\n", ""],
                "token_symbol": [None] * len(ids),
            }
        ),
        root / "text.parquet",
    )
    assignments = []
    splits = {}
    for f in (1, 2, 3):
        start = 5500 + (f - 1) * 1000
        splits[f] = {
            "fit": list(range(5000)),
            "calibration": list(range(5000, 5500)),
            "valid": list(range(start, start + 1000)),
        }
        assignments.extend((i, f, "train") for i in range(5500))
        assignments.extend((i, f, "valid") for i in [*splits[f]["valid"], 8499 + f])
    cols = zip(*assignments, strict=True)
    pq.write_table(
        pa.table(dict(zip(("row_id", "fold", "role"), cols, strict=True))), root / "folds.parquet"
    )
    monkeypatch.setattr(ld, "h4_splits", lambda _: splits, raising=False)

    def fit(ds, rows, hp, seed):
        assert rows.tolist() == list(range(5000))
        assert hp == se.DEFAULT_HP and seed == 7

    monkeypatch.setattr(tg, "fit", fit)
    monkeypatch.setattr(tg, "positive_scores", lambda model, x: x[:, 1] / 10.0)
    return root


def test_cli_gate_prints_json(dataset, capsys):
    assert lc.main(["gate", "--dataset", str(dataset)]) == 0
    out = json.loads(capsys.readouterr().out)
    assert out["protocol"] == "H4 v2" and out["decision"] == "ready for dry-run"
    assert out["needed"] == {"fit": 5000, "calibration": 500, "valid": 1000}
    assert out["trainable_with_text"] == 8500
    assert out["excluded"] == {"missing_text": 3, "no_fill": 0, "unknown": 0}
    assert out["folds"]["2"]["valid"]["classes"] == {"win": 400, "loss": 400, "unsellable": 200}
    assert out["descriptive_unique_rows_by_role"] == {
        "fit": 5000,
        "calibration": 500,
        "valid": 3000,
    }
    with pytest.raises(SystemExit):
        lc.main(["gate", "--dataset", str(dataset), "--min-items", "1"])


@pytest.mark.parametrize("role", ["fit", "calibration", "valid"])
def test_gate_per_role_no_duplicate_or_total_credit(dataset, role):
    splits = ld.h4_splits(dataset)
    ids = splits[2][role]
    ids[-1] = ids[0]
    out = lc.gate_dataset(dataset)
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
    assert lc.gate_dataset(dataset)["decision"] == "insufficient data"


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
    ds.x[5000:, 0] = 500
    batch, card = lc._numeric_fold(ds, features, split, 1)
    assert card["win_mean_bnb"] == pytest.approx(0.1)
    assert card["nonwin_mean_bnb"] == pytest.approx(-0.2 / 3)
    assert card["input_ranges"]["liquidity_bnb"] == [10, 10]
    tail = split["calibration"]
    expected = cal.fit_platt(ds.x[tail, 1] / 10.0, (ds.classes[tail] == "win").astype(int))
    assert card["numeric"] == expected.to_json()
    assert batch["buy"].sum() == 601


def test_calibration_rejects_collapse_and_reversal():
    y = np.array(["loss", "win", "loss", "win"])
    for vector in ([0.3] * 4, [0.9, 0.1] * 2, [np.nan, 0.8] * 2):
        with pytest.raises(lc.InvalidForecast):
            lc._platt(np.array(vector), y, np.array([0.1, 0.9]), "model")


def test_numeric_fallback_before_laya(dataset, tmp_path):
    features = pq.read_table(dataset / "features.parquet")
    pairs = pa.array([f"p{i % 29}" for i in range(len(features))])
    pq.write_table(features.set_column(1, "pair", pairs), dataset / "features.parquet")
    out = lc.compare_dataset(dataset, tmp_path / "absent")
    assert out["decision"] == "insufficient data"
    assert not out["paper_replay_candidate"]
    assert out["fallback_trigger"] == "numeric_buy_pairs_lt_30"
    assert out["numeric_buy_pairs_lt_30"] == [1, 2, 3]
    assert out["pooled"][lc.NUMERIC]["approved"] == 1800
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
    assert metrics["policy_abstentions"] == metrics["covered"] == 3000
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
        with pytest.raises(lc.InvalidForecast, match="p_win"):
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


def write_scores(dataset, root):
    rows, _ = ld.load_dataset(dataset)
    sidecars = root / "jsonl"
    sidecars.mkdir()
    for fold, split in ld.h4_splits(dataset).items():
        for role in ("calibration", "valid"):
            stem = f"fold_{fold}_{role}"
            identity = {"dataset_id": dataset.name, "fold": fold, "role": role}
            entries = [
                {
                    **identity,
                    "row_id": i,
                    "state_sha256": hashlib.sha256(ld.render_state(rows[i]).encode()).hexdigest(),
                }
                for i in split[role]
            ]
            sidecar = sidecars / f"{stem}.sidecar.json"
            sidecar.write_text(json.dumps({**identity, "rows": entries}))
            for model in ("zero_shot", "tuned"):
                path = root / "scores" / model / f"{stem}.scores.jsonl"
                path.parent.mkdir(parents=True, exist_ok=True)
                with path.open("w") as stream:
                    for entry in reversed(entries):
                        p = 0.7 if rows[entry["row_id"]].label == "win" else 0.6
                        stream.write(
                            json.dumps({**entry, "p_win": p if model == "tuned" else 0.4}) + "\n"
                        )
                if model == "tuned":
                    path.with_suffix(".meta.json").write_text(
                        json.dumps(
                            {
                                **identity,
                                **lc.LAYA_PIN,
                                "model_tag": model,
                                "rows": len(entries),
                                "checkpoint_sha256": {"weights": f"weights-{fold}"},
                                "scores_sha256": lc._sha256(path),
                                "sidecar_sha256": lc._sha256(sidecar),
                            }
                        )
                    )


def test_compare_cli_paired_metrics_and_full_stream_bypass(dataset, tmp_path, capsys):
    write_scores(dataset, tmp_path)
    scores = tmp_path / "scores"
    path = tmp_path / "reports" / "report.json"
    assert (
        lc.main(["compare", "--dataset", str(dataset), "--scores", str(scores), "--out", str(path)])
        == 0
    )
    report = json.loads(path.read_text())
    assert json.loads(capsys.readouterr().out)["decision"] == report["decision"] == "promoted"
    assert report["paper_replay_candidate"] and report["protocol"] == "H4 v2"
    assert report["dataset_id"] == dataset.name
    assert report["checkpoints"]["tuned/fold_1"] == {"weights": "weights-1"}
    assert report["calibration"]["1"]["tuned"]["a"] > 0
    assert report["calibration"]["1"]["numeric"]["a"] > 0
    assert report["bootstrap"]["estimate"] == pytest.approx(60)
    assert report["bootstrap"]["ci95"][0] > 0
    pooled = report["pooled"]
    assert set(pooled) == set(lc.VARIANTS)
    assert pooled["zero_shot_floor"]["brier"] == pytest.approx(0.24)
    numeric, veto = pooled[lc.NUMERIC], pooled[lc.VETO]
    assert numeric["approved"] == 1800 and veto["approved"] == 1200
    assert numeric["realized_net_bnb_total"] == pytest.approx(180)
    assert veto["realized_net_bnb_total"] == pytest.approx(240)
    for key in ("brier", "log_loss", "ece", "base_rate", "confident_wrong", "coverage"):
        assert numeric[key] == veto[key]
    assert pooled["laya_alone"]["brier"] < numeric["brier"]
    assert report["action_masks"]["1"]["veto"][:5] == [True, False, False, True, False]
    sensitivity = report["sensitivity"]
    assert not sensitivity["promotion_input"] and "Rust" in sensitivity["policy"]
    assert sensitivity["pooled"]["missing_text_rows"] == 3
    assert sensitivity["pooled"]["bypassed_numeric_buys"] == 2
    assert sensitivity["pooled"][lc.VETO]["approved"] == 1202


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
