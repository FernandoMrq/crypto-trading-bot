"""Synthetic offline tests for the Laya comparison harness and gate."""

from __future__ import annotations

import json
from pathlib import Path

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq

import calibration as cal
import laya_compare as lc
import laya_dataset as ld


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


def metric(brier: float, net: float | None, unsellable: int) -> dict:
    return {
        "brier": brier,
        "realized_net_bnb_per_buy": net,
        "approved_unsellable_count": unsellable,
    }


def test_promotion_requires_majority_better_brier_net_and_no_more_unsellable():
    majority = {
        1: {
            "numeric_alone": metric(0.20, 0.010, 2),
            "numeric_plus_laya_feature": metric(0.18, 0.020, 1),
        },
        2: {
            "numeric_alone": metric(0.20, 0.010, 1),
            "numeric_plus_laya_feature": metric(0.19, 0.015, 1),
        },
        3: {
            "numeric_alone": metric(0.20, 0.010, 1),
            "numeric_plus_laya_feature": metric(0.22, 0.005, 1),
        },
    }
    verdict = lc.promotion_check(majority)
    assert verdict["decision"] == "promoted"
    assert verdict["folds_combined_better"] == 2
    assert verdict["combined_unsellable"] == 3
    assert verdict["numeric_unsellable"] == 4

    minority = {
        1: majority[1],
        2: {
            "numeric_alone": metric(0.20, 0.010, 1),
            "numeric_plus_laya_feature": metric(0.21, 0.005, 1),
        },
        3: majority[3],
    }
    assert lc.promotion_check(minority)["decision"] == "not promoted"

    more_unsellable = {
        1: {
            "numeric_alone": metric(0.20, 0.010, 1),
            "numeric_plus_laya_feature": metric(0.18, 0.020, 2),
        },
        2: {
            "numeric_alone": metric(0.20, 0.010, 1),
            "numeric_plus_laya_feature": metric(0.18, 0.020, 2),
        },
        3: majority[3],
    }
    assert lc.promotion_check(more_unsellable)["decision"] == "not promoted"

    tie = {
        1: {
            "numeric_alone": metric(0.20, 0.010, 1),
            "numeric_plus_laya_feature": metric(0.20, 0.020, 1),
        },
        2: majority[2],
        3: majority[3],
    }
    assert lc.promotion_check(tie)["decision"] == "not promoted"
    assert lc.promotion_check({})["decision"] == "insufficient data"
    assert lc.promotion_check({1: {"numeric_alone": metric(0.2, 0.1, 0)}})["decision"] == (
        "insufficient data"
    )


def write_dataset(path: Path, classes: list[str], names: list[str | None]) -> Path:
    path.mkdir(parents=True)
    rows = len(classes)
    ids = list(range(rows))
    pq.write_table(
        pa.table(
            {
                "row_id": ids,
                "pair": [f"p{i}" for i in ids],
                "age_index": [0] * rows,
                "decision_ms": [1_000 * i for i in ids],
                "liquidity_bnb": [1.0] * rows,
            }
        ),
        path / "features.parquet",
    )
    pq.write_table(pa.table({"row_id": ids, "class": classes}), path / "labels.parquet")
    pq.write_table(
        pa.table(
            {
                "row_id": ids,
                "fold": pa.array([1] * rows, pa.int32()),
                "role": ["train"] * rows,
            }
        ),
        path / "folds.parquet",
    )
    pq.write_table(
        pa.table(
            {
                "row_id": ids,
                "token_name": names,
                "token_symbol": [None] * rows,
            }
        ),
        path / "text.parquet",
    )
    return path


def test_gate_counts_only_trainable_rows_with_sanitized_text(tmp_path):
    dataset = write_dataset(
        tmp_path / "d",
        ["win", "loss", "unsellable", "no_fill", "unknown"],
        ["Name", "\u0000\n", "Other", "NoFill", "Unknown"],
    )
    gate = lc.gate_dataset(dataset, min_items=3)
    assert gate["decision"] == "insufficient data"
    assert gate["trainable_items"] == 3
    assert gate["trainable_with_text"] == 2
    assert gate["trainable_with_text_by_class"] == {"win": 1, "loss": 0, "unsellable": 1}

    ok = lc.gate_dataset(dataset, min_items=2)
    assert ok["decision"] == "ready for dry-run"
    assert ok["needed"] == 2
    assert lc.gate_dataset(write_dataset(tmp_path / "e", ["win", "loss"], ["A", None]), 2)[
        "trainable_with_text"
    ] == 1
    assert lc.gate_dataset(write_dataset(tmp_path / "f", ["win", "loss"], ["A", "B"]), 2)[
        "decision"
    ] == "ready for dry-run"


def test_cli_gate_prints_json(tmp_path, capsys):
    dataset = write_dataset(tmp_path / "d", ["win"], ["A"])
    assert lc.main(["gate", "--dataset", str(dataset), "--min-items", "2"]) == 0
    out = json.loads(capsys.readouterr().out)
    assert out["decision"] == "insufficient data"
    assert out["needed"] == 2
    assert ld.TRAIN_CLASSES == ("win", "loss", "unsellable")
