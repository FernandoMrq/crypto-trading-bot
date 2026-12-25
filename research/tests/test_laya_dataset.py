"""Synthetic tests for the fold-aware Laya dataset builder."""

from __future__ import annotations

import hashlib
import json
from datetime import datetime
from pathlib import Path

import pyarrow as pa
import pyarrow.parquet as pq
import pytest

import laya_dataset as ld


@pytest.fixture(autouse=True)
def clean_repo(monkeypatch):
    monkeypatch.setattr(ld, "_repo_state", lambda: ("a" * 40, False))


def write_raw(
    path: Path,
    *,
    classes: list[str],
    names: list[str | None],
    symbols: list[str | None],
    fold_rows: list[tuple[int, int, str]] | None = None,
    text_row_ids: list[int] | None = None,
    with_text: bool = True,
    times: list[int] | None = None,
    pairs: list[str] | None = None,
    nets: list[float | None] | None = None,
) -> Path:
    path.mkdir(parents=True, exist_ok=True)
    rows = len(classes)
    ids = list(range(rows))
    (path / "summary.json").write_text(
        json.dumps(
            {"dataset_id": path.name, "from_ms": ld.H4_START_MS, "to_ms": ld.H4_FIRST_END_MS}
        )
    )
    pq.write_table(
        pa.table(
            {
                "row_id": ids,
                "pair": pairs or [f"p{i}" for i in ids],
                "age_index": [0] * rows,
                "decision_ms": times or [i * 3_600_000 for i in ids],
                "age_blocks": [float(i) for i in ids],
                "liquidity_bnb": [None if i % 2 else 2.5 for i in ids],
            }
        ),
        path / "features.parquet",
    )
    labels = {"row_id": ids, "class": classes}
    if nets is not None:
        labels["net_bnb"] = nets
    pq.write_table(pa.table(labels), path / "labels.parquet")
    folds = fold_rows or [(1, 0, "train"), (1, 1, "train"), (1, 2, "valid")]
    pq.write_table(
        pa.table(
            {
                "row_id": [r[1] for r in folds],
                "fold": pa.array([r[0] for r in folds], pa.int32()),
                "role": [r[2] for r in folds],
            }
        ),
        path / "folds.parquet",
    )
    if with_text:
        text_ids = text_row_ids if text_row_ids is not None else ids
        pq.write_table(
            pa.table(
                {
                    "row_id": text_ids,
                    "token_name": names,
                    "token_symbol": symbols,
                }
            ),
            path / "text.parquet",
        )
    return path


def write_synthetic(path: Path) -> Path:
    return write_raw(
        path,
        classes=["win", "no_fill", "unsellable", "unknown", "loss", "win", "win"],
        names=["Evil\u0000\nToken", None, "A" * 100, "Unknown", "Lossy", None, "Last"],
        symbols=["TOK\u007f", None, "\t\n", "UNK", "LOSE", "S\nYM", None],
        nets=[1.25, None, -1.0, None, -0.5, 2.0, None],
        times=[i * 3_600_000 for i in (0, 1, 4, 3, 2, 5, 6)],
        fold_rows=[
            (1, 2, "valid"),
            (1, 4, "train"),  # trainable loss
            (1, 0, "train"),  # win
            (1, 1, "train"),  # no_fill excluded
            (1, 3, "valid"),  # unknown excluded
            (2, 0, "train"),
            (2, 2, "train"),
            (2, 4, "train"),
            (2, 5, "valid"),
            (3, 5, "train"),
            (3, 4, "train"),
            (3, 2, "train"),
            (3, 0, "train"),
            (3, 6, "valid"),
        ],
    )


def read_jsonl(path: Path) -> list[dict]:
    text = path.read_text(encoding="utf-8")
    return [json.loads(line) for line in text.splitlines() if line]


def test_sanitize_strips_controls_and_caps_length():
    cleaned = ld.sanitize_text("\u0000Evil\n\tNa\u007fme")
    assert cleaned == "Evil Na me"
    assert not any(ord(ch) < 32 or ord(ch) == 127 for ch in cleaned)
    assert len(ld.sanitize_text("A" * 200)) == ld.TEXT_CAP
    assert ld.sanitize_text(None) == ld.MISSING_TEXT
    assert ld.sanitize_text(" \n\t\u0000") == ld.MISSING_TEXT


def test_render_state_contains_only_point_in_time_facts():
    row = ld.Row(
        row_id=0,
        pair="p0",
        age_index=1,
        decision_ms=5_000,
        features=(("age_blocks", 12.0), ("liquidity_bnb", None), ("buys_60s", 3.0)),
        label="win",
        token_name="Evil\u0000 Name",
        token_symbol="SYM\nBOL",
    )
    state = ld.render_state(row)
    assert "token_name=Evil Name" in state
    assert "token_symbol=SYM BOL" in state
    assert "pair=p0" in state
    assert "age_index=1" in state
    assert "age_blocks=12" in state
    assert "liquidity_bnb=missing" in state
    assert "buys_60s=3" in state
    assert "win" not in state.split("features:")[0]
    assert not any(ord(ch) < 32 or ord(ch) == 127 for ch in state)
    long_text = ld.render_state(
        ld.Row(
            row_id=1,
            pair="p1",
            age_index=0,
            decision_ms=6_000,
            features=(),
            label="loss",
            token_name="B" * 500,
            token_symbol=None,
        )
    )
    assert "B" * (ld.TEXT_CAP + 1) not in long_text
    assert "token_symbol=<missing>" in long_text


def test_h4_splits_round_up_tail_and_keep_time_ties_without_validation(tmp_path):
    times = [0, 2, 1, 3, 4, 5, 6, 7, 7, 9, 10]
    dataset = write_raw(
        tmp_path / "ties",
        classes=["win"] * 11,
        names=["Name"] * 11,
        symbols=[None] * 11,
        times=[t * 3_600_000 for t in times],
        fold_rows=[(4, i, "train") for i in reversed(range(11))],
    )

    assert ld.h4_splits(dataset) == {
        4: {"fit": [0, 2, 1, 3, 4, 5, 6], "calibration": [7, 8, 9, 10], "valid": []}
    }


def test_h4_purges_before_text_filtering_at_both_boundaries(tmp_path):
    hour = 3_600_000
    embargo = 31 * 60_000
    cal, valid = 12 * hour, 14 * hour
    times = [i * hour for i in range(10)] + [
        cal - embargo, cal - embargo + 1, cal, cal + hour, valid - embargo, valid - embargo + 1,
        valid, valid + hour, valid + hour,
    ]
    pairs = [f"p{i}" for i in range(19)]
    pairs[12] = pairs[0]  # Textless calibration row purges fit.
    pairs[16] = pairs[1]  # Textless validation row purges fit.
    pairs[17] = pairs[13]  # Validation also purges calibration.
    dataset = write_raw(
        tmp_path / "boundaries",
        classes=["win"] * 19,
        names=[None if i in (2, 12, 16) else "Name" for i in range(19)],
        symbols=["\n\0"] * 19,
        times=times,
        pairs=pairs,
        fold_rows=[(1, i, "train" if i < 16 else "valid") for i in reversed(range(19))],
    )

    assert ld.h4_splits(dataset)[1] == {
        "fit": list(range(3, 11)), "calibration": [14], "valid": [17, 18]
    }
    report = ld.build_laya_dataset(dataset, tmp_path / "out")
    fold = report["folds"]["1"]
    assert fold["fit"]["purged"] == 3
    assert fold["calibration"]["purged"] == 2
    assert all(stats["excluded"]["missing_text"] == 1 for stats in fold.values())
    assert report["excluded"]["missing_text"] == 3


def test_three_folds_ordered_identities_and_deterministic_hashes(tmp_path):
    dataset = write_synthetic(tmp_path / "dataset")
    out = tmp_path / "out"
    other = tmp_path / "other"
    expected = {
        1: {"fit": [0], "calibration": [4], "valid": [2]},
        2: {"fit": [0, 4], "calibration": [2], "valid": [5]},
        3: {"fit": [0, 4, 2], "calibration": [5], "valid": [6]},
    }

    assert ld.h4_splits(dataset) == expected
    report = ld.build_laya_dataset(dataset, out)
    ld.build_laya_dataset(dataset, other)

    assert json.loads((out / "manifest.json").read_text()) == report
    assert report["protocol"] == "H4 v2"
    assert report["dataset_id"] == dataset.name
    assert report["source_dataset"] == str(dataset)
    assert (report["repo_commit"], report["repo_dirty"]) == ld._repo_state()
    assert len(report["repo_commit"]) == 40 and type(report["repo_dirty"]) is bool
    assert report["range"] == {"from_ms": ld.H4_START_MS, "to_ms": ld.H4_FIRST_END_MS}
    assert report["input_sha256"] == {
        p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in dataset.iterdir()
    }
    assert report["config_sha256"] == ld.FROZEN_CONFIG_SHA256
    assert len(report["config_sha256"]) == 7
    assert datetime.fromisoformat(report["created_utc"]).utcoffset().total_seconds() == 0
    assert report["rows"] == 7 and report["with_text"] == 5
    assert report["excluded"] == {"no_fill": 1, "unknown": 1, "missing_text": 0}
    assert report["excluded_labels"]["1"] == {
        "train": {"no_fill": 1, "unknown": 0}, "valid": {"no_fill": 0, "unknown": 1}
    }
    assert report["folds"]["3"]["fit"]["classes"] == {"win": 1, "loss": 1, "unsellable": 1}
    assert len(list(out.glob("*.jsonl"))) == 9
    rows, _ = ld.load_dataset(dataset)
    for fold, roles in expected.items():
        for role, ids in roles.items():
            stats = report["folds"][str(fold)][role]
            assert stats["items"] == stats["with_text"] == len(ids)
            for key, suffix in (("jsonl", ".jsonl"), ("sidecar", ".sidecar.json")):
                name = f"fold_{fold}_{role}{suffix}"
                data = (out / name).read_bytes()
                assert stats[key] == name
                assert data == (other / name).read_bytes()
                assert stats[f"{key}_sha256"] == hashlib.sha256(data).hexdigest()
            cases = read_jsonl(out / stats["jsonl"])
            sidecar = json.loads((out / stats["sidecar"]).read_text())
            identity = {"dataset_id": dataset.name, "fold": fold, "role": role}
            assert {k: sidecar[k] for k in identity} == identity
            assert sidecar["jsonl"] == stats["jsonl"]
            assert sidecar["jsonl_sha256"] == stats["jsonl_sha256"]
            for i, case, entry in zip(ids, cases, sidecar["rows"], strict=True):
                row = rows[i]
                assert case == {
                    "state": ld.render_state(row),
                    "questions": {ld.QUESTION_ID: ld.QUESTION},
                    "expected": {ld.QUESTION_ID: row.label},
                }
                assert entry == {
                    **identity,
                    "row_id": i,
                    "pair": row.pair,
                    "decision_ms": row.decision_ms,
                    "label": row.label,
                    "net_bnb": row.net_bnb,
                    "state_sha256": hashlib.sha256(case["state"].encode("utf-8")).hexdigest(),
                }
    assert rows[0].net_bnb == 1.25 and rows[6].net_bnb is None
    assert read_jsonl(out / "fold_1_fit.jsonl")[0]["state"].startswith(
        "token_name=Evil Token; token_symbol=TOK; pair=p0"
    )
    assert read_jsonl(out / "fold_1_valid.jsonl")[0]["state"].startswith(
        f"token_name={'A' * ld.TEXT_CAP}; token_symbol=<missing>;"
    )
    assert read_jsonl(out / "fold_2_valid.jsonl")[0]["state"].startswith(
        "token_name=<missing>; token_symbol=S YM;"
    )


def test_state_and_hash_ignore_outcomes_fold_and_future_text(tmp_path):
    states, hashes = [], []
    for fold, label, nets in [(1, "win", None), (2, "loss", [-9.125, 1.0, 2.0])]:
        dataset = write_raw(
            tmp_path / f"dataset{fold}",
            classes=[label, "loss", "win"],
            names=["Tökén", None, f"Future{fold}"],
            symbols=[None, "\0\n", None],
            pairs=["p0", "p1", "p1"],
            nets=nets,
            fold_rows=[(fold, i, "valid") for i in range(3)],
        )
        out = tmp_path / f"out{fold}"
        report = ld.build_laya_dataset(dataset, out)
        valid = report["folds"][str(fold)]["valid"]
        cases = read_jsonl(out / valid["jsonl"])
        entries = json.loads((out / valid["sidecar"]).read_text())["rows"]
        assert [entry["row_id"] for entry in entries] == [0, 2]
        assert entries[0]["net_bnb"] == (None if nets is None else nets[0])
        assert cases[0]["expected"] == {"outcome": label}
        states.append(cases[0]["state"])
        hashes.append(entries[0]["state_sha256"])
        assert (out / f"fold_{fold}_fit.jsonl").read_bytes() == b""
    assert states[0] == states[1] == (
        "token_name=Tökén; token_symbol=<missing>; pair=p0; age_index=0; "
        "features: age_blocks=0; liquidity_bnb=2.5"
    )
    assert hashes[0] == hashes[1] == hashlib.sha256(states[0].encode("utf-8")).hexdigest()


def test_missing_or_misaligned_text_fails(tmp_path):
    no_text = write_raw(
        tmp_path / "no_text",
        classes=["win"],
        names=[None],
        symbols=[None],
        with_text=False,
    )
    with pytest.raises(ld.LayaDatasetError, match="text.parquet"):
        ld.build_laya_dataset(no_text, tmp_path / "out3")

    mismatch = write_raw(
        tmp_path / "mismatch",
        classes=["win", "loss"],
        names=["a", "b"],
        symbols=["A", "B"],
        text_row_ids=[1, 0],
    )
    with pytest.raises(ld.LayaDatasetError, match="row ids"):
        ld.build_laya_dataset(mismatch, tmp_path / "out4")


def test_reject_duplicate_roles_and_outcome_features(tmp_path):
    duplicate = write_raw(
        tmp_path / "duplicate",
        classes=["win"],
        names=["Name"],
        symbols=[None],
        fold_rows=[(1, 0, "train"), (1, 0, "valid")],
    )
    with pytest.raises(ld.LayaDatasetError, match="appears twice"):
        ld.h4_splits(duplicate)

    dataset = write_synthetic(tmp_path / "leak")
    features = dataset / "features.parquet"
    pq.write_table(pq.read_table(features).append_column("net_bnb", pa.array([1.0] * 7)), features)
    with pytest.raises(ld.LayaDatasetError, match="outcome"):
        ld.build_laya_dataset(dataset, tmp_path / "out")


def test_cli_prints_counts(tmp_path, capsys):
    dataset = write_synthetic(tmp_path / "dataset")
    out = tmp_path / "out"
    assert ld.main(["--dataset", str(dataset), "--out", str(out)]) == 0
    report = json.loads(capsys.readouterr().out)
    fit = report["folds"]["1"]["fit"]
    assert fit["items"] == fit["with_text"] == 1
    assert fit["classes"] == {"win": 1, "loss": 0, "unsellable": 0}
    assert (out / fit["sidecar"]).is_file()
    assert report == json.loads((out / "manifest.json").read_text())


@pytest.mark.parametrize("end", [1799712000000, 1800316800000])
def test_frozen_ranges_allowed(tmp_path, end):
    dataset = write_synthetic(tmp_path / "dataset")
    bounds = {"from_ms": 1797897600000, "to_ms": end}
    (dataset / "summary.json").write_text(json.dumps({"dataset_id": dataset.name, **bounds}))
    assert ld.provenance(dataset)["range"] == bounds


@pytest.mark.parametrize(
    "start,end",
    [
        (0, 30_000_000),
        (1797897600001, 1799712000000),
        (1797897600000, 1800316800001),
        (1797897600000.0, 1800316800000),
        (1797897600000, 1799712000000.0),
    ],
)
def test_range_must_be_frozen(tmp_path, start, end):
    dataset = write_synthetic(tmp_path / "dataset")
    (dataset / "summary.json").write_text(
        json.dumps({"dataset_id": dataset.name, "from_ms": start, "to_ms": end})
    )
    with pytest.raises(ld.LayaDatasetError, match="frozen range"):
        ld.provenance(dataset)


def test_dirty_repo_leaves_output_untouched(tmp_path, monkeypatch):
    dataset = write_synthetic(tmp_path / "dataset")
    out = tmp_path / "out"
    monkeypatch.setattr(ld, "_repo_state", lambda: ("b" * 40, True))
    with pytest.raises(ld.LayaDatasetError, match="repository worktree is dirty"):
        ld.build_laya_dataset(dataset, out)
    assert not out.exists()

    out.mkdir()
    manifest = out / "manifest.json"
    manifest.write_text("original")
    with pytest.raises(ld.LayaDatasetError, match="repository worktree is dirty"):
        ld.build_laya_dataset(dataset, out)
    assert list(out.iterdir()) == [manifest] and manifest.read_text() == "original"


def test_summary_and_frozen_configs_required(tmp_path, monkeypatch):
    dataset = write_synthetic(tmp_path / "dataset")
    out = tmp_path / "out"
    with monkeypatch.context() as patch:
        patch.setitem(ld.FROZEN_CONFIG_SHA256, "config/features.toml", "0" * 64)
        with pytest.raises(ld.LayaDatasetError, match="config/features.toml"):
            ld.build_laya_dataset(dataset, out)
    summary = dataset / "summary.json"
    summary.write_text(json.dumps({"dataset_id": "wrong", "from_ms": 0, "to_ms": 1}))
    with pytest.raises(ld.LayaDatasetError, match="dataset_id"):
        ld.build_laya_dataset(dataset, out)
    summary.unlink()
    with pytest.raises(ld.LayaDatasetError, match="summary.json"):
        ld.build_laya_dataset(dataset, out)
    assert not out.exists()


def test_excluded_labels_neither_purge_earlier_pairs_nor_enter_splits(tmp_path):
    dataset = write_raw(
        tmp_path / "dataset",
        classes=["win", "loss", "no_fill", "unknown", "win"],
        names=["Token"] * 5,
        symbols=[None] * 5,
        pairs=["a", "b", "a", "b", "c"],
        fold_rows=[(1, i, "train" if i < 2 else "valid") for i in range(5)],
    )
    assert ld.h4_splits(dataset)[1] == {"fit": [0], "calibration": [1], "valid": [4]}
