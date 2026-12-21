"""Synthetic offline tests for the strategy evaluation harness."""

from __future__ import annotations

import json

import numpy as np

import calibration as cal
import strategy_eval as se
import train_gbt as tg


def make_dataset(
    feature_names: list[str],
    *,
    classes: list[str],
    net: np.ndarray | None = None,
    x: np.ndarray | None = None,
    decision_ms: np.ndarray | None = None,
    folds: dict[int, np.ndarray] | None = None,
) -> tg.Dataset:
    rows = len(classes)
    if x is None:
        x = np.zeros((rows, len(feature_names)), dtype=np.float32)
    if net is None:
        net = np.zeros(rows, dtype=np.float64)
    if decision_ms is None:
        decision_ms = np.arange(rows, dtype=np.int64) * 1_000
    if folds is None:
        folds = {1: np.full(rows, 2, dtype=np.int8)}
    return tg.Dataset(
        dataset_id="a" * 64,
        manifest_sha256="b" * 64,
        embargo_ms=1_000,
        feature_names=list(feature_names),
        x=np.asarray(x, dtype=np.float32),
        decision_ms=np.asarray(decision_ms, dtype=np.int64),
        classes=np.asarray(classes, dtype=object),
        net_bnb=np.asarray(net, dtype=np.float64),
        folds=folds,
    )


def snapshot_dataset(*, eligible_rows: int = 60) -> tg.Dataset:
    rows = 120
    features = ["age_blocks", *se.SNAPSHOT_COLUMNS]
    x = np.zeros((rows, len(features)), dtype=np.float32)
    x[:, 0] = np.arange(rows)
    # sellable=1, buy_tax=100, sell_tax=100, lp_burned=9000 is the safe default.
    x[:, 1:] = [1.0, 100.0, 100.0, 9_000.0]
    x[:eligible_rows, 1:] = [1.0, 500.0, 500.0, 5_000.0]
    if eligible_rows < rows:
        groups = rows - eligible_rows
        per = groups // 4
        start = eligible_rows
        x[start : start + per, 1] = 0.0  # sellable = no
        x[start + per : start + 2 * per, 3] = 501.0  # sell tax too high
        x[start + 2 * per : start + 3 * per, 2] = 501.0  # buy tax too high
        x[start + 3 * per :, 4] = 4_999.0  # LP burn too low
    classes = ["win"] * 45 + ["loss"] * 15 + ["unsellable"] * (rows - 60)
    if eligible_rows != 60:
        classes = ["win"] * (eligible_rows // 2) + ["loss"] * (eligible_rows - eligible_rows // 2)
        classes += ["win"] * ((rows - eligible_rows) // 2)
        classes += ["loss"] * (rows - eligible_rows - (rows - eligible_rows) // 2)
    net = np.where(
        np.asarray(classes) == "win",
        0.10 if eligible_rows == 60 else 0.05,
        np.where(np.asarray(classes) == "loss", -0.05, -0.02),
    )
    return make_dataset(features, classes=classes, net=net, x=x)


def test_survival_screen_reports_counts_unsellable_and_net():
    out = se.survival_screen(snapshot_dataset())
    fold = out["folds"]["1"]
    assert out["verdict"] == "supported"
    assert out["min_snapshot_covered_per_fold"] == se.MIN_SNAPSHOT_COVERED_PER_FOLD
    assert out["snapshot_covered_rows"] == 120
    assert out["trainable_rows"] == 120
    assert fold["rows"] == 120
    assert fold["snapshot_covered_rows"] == 120
    assert fold["eligible_rows"] == 60
    assert fold["eligible_share"] == 0.5
    assert fold["approve_all_unsellable"] == 60
    assert fold["approve_all_unsellable_rate"] == 0.5
    assert fold["screen_unsellable"] == 0
    assert fold["screen_unsellable_rate"] == 0.0
    assert np.isclose(fold["approve_all_net_bnb_total"], 2.55)
    assert np.isclose(fold["approve_all_net_bnb_mean"], 0.02125)
    assert np.isclose(fold["screen_net_bnb_total"], 3.75)
    assert np.isclose(fold["screen_net_bnb_mean"], 0.0625)
    assert fold["screen_better"] is True


def test_survival_screen_tie_is_not_supported():
    ds = snapshot_dataset(eligible_rows=120)
    ds = make_dataset(
        ds.feature_names,
        classes=list(ds.classes),
        net=ds.net_bnb,
        x=ds.x,
        folds=ds.folds,
    )
    out = se.survival_screen(ds)
    fold = out["folds"]["1"]
    assert fold["eligible_rows"] == 120
    assert fold["approve_all_unsellable"] == fold["screen_unsellable"] == 0
    assert np.isclose(fold["approve_all_net_bnb_mean"], fold["screen_net_bnb_mean"])
    assert fold["screen_better"] is False
    assert out["verdict"] == "not supported"


def test_survival_screen_is_insufficient_without_snapshot_evidence():
    rows = 120
    missing = make_dataset(
        ["age_blocks", "sellable"],
        classes=["win"] * rows,
        x=np.ones((rows, 2), dtype=np.float32),
    )
    out = se.survival_screen(missing)
    assert out["verdict"] == "insufficient data"
    assert "missing snapshot features" in out["reason"]
    assert "buy_tax_bps" in out["reason"]
    assert out["folds"] == {}

    sparse_x = np.ones((rows, 1 + len(se.SNAPSHOT_COLUMNS)), dtype=np.float32)
    sparse_x[:, 1:] = [1.0, 100.0, 100.0, 9_000.0]
    sparse_x[4:, 1:] = np.nan
    sparse = make_dataset(
        ["age_blocks", *se.SNAPSHOT_COLUMNS],
        classes=["win"] * rows,
        x=sparse_x,
    )
    sparse_out = se.survival_screen(sparse)
    assert sparse_out["verdict"] == "insufficient data"
    assert sparse_out["folds"]["1"]["snapshot_covered_rows"] == 4
    assert sparse_out["folds"]["1"]["status"].startswith("insufficient data: snapshot coverage")

    no_trainable = make_dataset(
        ["age_blocks", *se.SNAPSHOT_COLUMNS],
        classes=["no_fill"] * rows,
        x=np.ones((rows, 1 + len(se.SNAPSHOT_COLUMNS)), dtype=np.float32),
    )
    empty_out = se.survival_screen(no_trainable)
    assert empty_out["verdict"] == "insufficient data"
    assert empty_out["folds"]["1"]["status"] == "insufficient data: no validation rows"


def test_flow_feature_evaluation_tie_and_insufficient_behavior(monkeypatch):
    ds = make_dataset(
        ["age_blocks", *se.NEW_FLOW_FEATURES],
        classes=["win", "loss", "win", "loss"],
        folds={1: np.zeros(4, dtype=np.int8), 2: np.zeros(4, dtype=np.int8)},
    )
    missing = make_dataset(["age_blocks", "buys_60s"], classes=["win", "loss"])
    missing_out = se.flow_feature_evaluation(missing)
    assert missing_out["verdict"] == "insufficient data"
    assert "missing new features" in missing_out["reason"]

    def metric(brier: float, ev: float, unsellable: int, net: float) -> dict:
        return {
            "brier": brier,
            "ev_net_bnb_per_row": ev,
            "approved_unsellable_count": unsellable,
            "approved_net_bnb_per_buy": net,
        }

    def run(base: dict, enriched: dict, fold_none: int | None = None):
        def fake_train(data, fold, hp=None, seed=se.SEED):
            if fold == fold_none:
                return None
            is_baseline = len(data.feature_names) == 1
            return dict(base if is_baseline else enriched)

        monkeypatch.setattr(se, "train_and_evaluate_fold", fake_train)
        return se.flow_feature_evaluation(ds)

    tie = run(metric(0.20, 0.01, 1, 0.02), metric(0.20, 0.01, 1, 0.02))
    assert tie["verdict"] == "not supported"
    assert tie["better_folds"] == 0
    assert tie["total_folds"] == tie["comparable_folds"] == 2

    incomplete = run(
        metric(0.20, 0.01, 1, 0.02),
        metric(0.18, 0.02, 1, 0.03),
        fold_none=2,
    )
    assert incomplete["verdict"] == "insufficient data"
    assert incomplete["total_folds"] == 2
    assert incomplete["comparable_folds"] == 1
    assert incomplete["folds"]["2"]["status"] == "insufficient data"

    supported = run(metric(0.20, 0.01, 1, 0.02), metric(0.18, 0.02, 1, 0.03))
    assert supported["verdict"] == "supported"
    assert supported["better_folds"] == 2

    worse_net = run(metric(0.20, 0.01, 1, 0.02), metric(0.18, 0.02, 1, 0.01))
    assert worse_net["verdict"] == "not supported"
    assert worse_net["better_folds"] == 0
    assert worse_net["folds"]["1"]["net_better"] is False

    worse_unsellable = run(metric(0.20, 0.01, 1, 0.02), metric(0.18, 0.02, 2, 0.03))
    assert worse_unsellable["verdict"] == "not supported"
    assert worse_unsellable["enriched_approved_unsellable"] == 4
    assert worse_unsellable["baseline_approved_unsellable"] == 2


def test_training_and_calibration_never_touch_validation_or_holdout(monkeypatch):
    feature_names = ["age_blocks", "liquidity_bnb"]
    rows = 35
    x = np.column_stack(
        [
            np.linspace(-3.0, 3.0, rows, dtype=np.float32),
            np.ones(rows, dtype=np.float32),
        ]
    )
    classes = (
        ["win", "loss"] * 8
        + ["win", "loss", "win", "loss"]
        + ["win", "loss", "unsellable", "win", "loss", "win", "loss", "unsellable", "win", "loss"]
        + ["win"] * 5
    )
    roles = np.zeros(rows, dtype=np.int8)
    roles[:20] = 1
    roles[20:30] = 2
    decision_ms = np.concatenate(
        [np.arange(20) * 1_000, 100_000 + np.arange(10) * 1_000, 200_000 + np.arange(5) * 1_000]
    )
    ds = make_dataset(
        feature_names,
        classes=classes,
        x=x,
        decision_ms=decision_ms,
        folds={1: roles},
    )
    assert ds.decision_ms[20] - ds.decision_ms[19] >= ds.embargo_ms

    fit_rows, cal_rows, valid_rows = se.training_rows(ds, 1)
    assert fit_rows.tolist() == list(range(16))
    assert cal_rows.tolist() == list(range(16, 20))
    assert valid_rows.tolist() == list(range(20, 30))
    assert ds.decision_ms[fit_rows].max() < ds.decision_ms[cal_rows].min()
    assert set(fit_rows.tolist()).isdisjoint(valid_rows.tolist())
    assert set(cal_rows.tolist()).isdisjoint(valid_rows.tolist())
    assert set(fit_rows.tolist() + cal_rows.tolist()).isdisjoint(range(20, rows))

    fit_calls: list[np.ndarray] = []

    class FakeModel:
        def predict_proba(self, values: np.ndarray) -> np.ndarray:
            p = 1.0 / (1.0 + np.exp(-np.asarray(values[:, 0], dtype=np.float64)))
            return np.column_stack([1.0 - p, p])

    def fake_fit(data, fit_on, hp, seed):
        fit_calls.append(np.asarray(fit_on).copy())
        assert int(np.sum(data.folds[1][fit_on] == 1)) == len(fit_on)
        return FakeModel()

    cal_calls: list[tuple[np.ndarray, np.ndarray]] = []

    def spy_choose(p, y):
        cal_calls.append((np.asarray(p).copy(), np.asarray(y).copy()))
        return cal.Calibrator("platt", a=1.0, b=0.0), {"chosen": "platt"}

    monkeypatch.setattr(se.tg, "fit", fake_fit)
    monkeypatch.setattr(se.cal, "choose_calibrator", spy_choose)
    out = se.train_and_evaluate_fold(
        ds, 1, hp={"num_leaves": 2, "n_estimators": 1, "min_child_samples": 2}, seed=3
    )
    assert out is not None
    assert out["rows"] == 10
    assert out["fit_rows"] == 16
    assert out["calibration_rows"] == 4
    assert out["calibration"] == "platt"
    assert len(fit_calls) == 1
    assert fit_calls[0].tolist() == fit_rows.tolist()
    assert not set(fit_calls[0].tolist()) & set(valid_rows.tolist())
    assert not set(fit_calls[0].tolist()) & set(range(30, rows))
    assert len(cal_calls) == 1
    cal_p, cal_y = cal_calls[0]
    expected_p = FakeModel().predict_proba(ds.x[cal_rows])[:, 1]
    assert np.allclose(cal_p, expected_p)
    assert cal_y.tolist() == (ds.classes[cal_rows] == "win").astype(int).tolist()


def test_flow_feature_evaluation_is_deterministic():
    rows = 120
    feature_names = ["age_blocks", "liquidity_bnb", *se.NEW_FLOW_FEATURES]
    rng = np.random.default_rng(11)
    x = rng.normal(size=(rows, len(feature_names))).astype(np.float32)
    x[::7, 2:] = np.nan
    pattern = ["win", "loss", "unsellable", "win", "loss"]
    classes = [pattern[i % len(pattern)] for i in range(rows)]
    net = {
        "win": 0.05,
        "loss": -0.03,
        "unsellable": -0.02,
    }
    net_bnb = np.array([net[c] for c in classes], dtype=np.float64)
    roles_1 = np.zeros(rows, dtype=np.int8)
    roles_1[:40] = 1
    roles_1[40:80] = 2
    roles_2 = np.zeros(rows, dtype=np.int8)
    roles_2[:80] = 1
    roles_2[80:] = 2
    ds = make_dataset(
        feature_names,
        classes=classes,
        net=net_bnb,
        x=x,
        decision_ms=np.arange(rows, dtype=np.int64) * 1_000,
        folds={1: roles_1, 2: roles_2},
    )
    hp = {"num_leaves": 4, "n_estimators": 5, "min_child_samples": 2, "learning_rate": 0.1}
    first = se.flow_feature_evaluation(ds, hp=hp, seed=7)
    second = se.flow_feature_evaluation(ds, hp=hp, seed=7)
    assert json.dumps(first, sort_keys=True) == json.dumps(second, sort_keys=True)
    assert first["total_folds"] == first["comparable_folds"] == 2
    assert first["verdict"] in ("supported", "not supported", "insufficient data")
    for fold in ("1", "2"):
        entry = first["folds"][fold]
        assert {
            "baseline",
            "enriched",
            "brier_better",
            "ev_better",
            "net_better",
            "fold_better",
        } <= set(entry)
        for side in ("baseline", "enriched"):
            metrics = entry[side]
            assert {
                "brier",
                "log_loss",
                "ece",
                "ev_net_bnb_per_row",
                "approved_unsellable_count",
                "net_bnb_mean",
                "fit_rows",
                "calibration_rows",
            } <= set(metrics)
            assert np.isfinite(metrics["brier"])
            assert np.isfinite(metrics["ev_net_bnb_per_row"])


def test_evaluate_dataset_marks_offline_evidence_and_combines_verdicts(monkeypatch, tmp_path):
    ds = make_dataset(["age_blocks"], classes=["win", "loss"])
    monkeypatch.setattr(se.tg, "load_dataset", lambda path: ds)
    monkeypatch.setattr(se, "survival_screen", lambda data: {"verdict": "insufficient data"})
    monkeypatch.setattr(se, "flow_feature_evaluation", lambda data: {"verdict": "not supported"})
    report = se.evaluate_dataset(tmp_path)
    assert report["dataset_id"] == "a" * 64
    assert report["verdict"] == "insufficient data"
    assert report["offline_evidence_only"] is True
    assert report["not_a_tradable_verdict"] is True
    assert report["holdout_touched"] is False
    assert report["survival"]["verdict"] == "insufficient data"
    assert report["flow_buyer"]["verdict"] == "not supported"
