"""Synthetic tests for the fold-aware Laya dataset builder."""

from __future__ import annotations

import json
from pathlib import Path

import pyarrow as pa
import pyarrow.parquet as pq
import pytest

import laya_dataset as ld


def write_raw(
    path: Path,
    *,
    classes: list[str],
    names: list[str | None],
    symbols: list[str | None],
    fold_rows: list[tuple[int, int, str]] | None = None,
    text_row_ids: list[int] | None = None,
    with_text: bool = True,
) -> Path:
    path.mkdir(parents=True, exist_ok=True)
    rows = len(classes)
    ids = list(range(rows))
    pq.write_table(
        pa.table(
            {
                "row_id": ids,
                "pair": [f"p{i}" for i in ids],
                "age_index": [0] * rows,
                "decision_ms": [1_000 + i * 1_000 for i in ids],
                "age_blocks": [float(i) for i in ids],
                "liquidity_bnb": [None if i % 2 else 2.5 for i in ids],
            }
        ),
        path / "features.parquet",
    )
    pq.write_table(
        pa.table({"row_id": ids, "class": classes}),
        path / "labels.parquet",
    )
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
        classes=["win", "no_fill", "unsellable", "unknown", "loss"],
        names=["Evil\u0000\nToken", None, "A" * 100, "Unknown", "Lossy"],
        symbols=["TOK\u007f", None, "\t\n", "UNK", "LOSE"],
        fold_rows=[
            (1, 2, "valid"),
            (1, 4, "train"),  # trainable loss
            (1, 0, "train"),  # win
            (1, 1, "train"),  # no_fill excluded
            (1, 3, "valid"),  # unknown excluded
            (2, 0, "train"),
            (2, 2, "train"),
            (2, 4, "valid"),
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


def test_fold_files_use_exact_roles_embargo_and_deterministic_order(tmp_path):
    dataset = write_synthetic(tmp_path / "dataset")
    out_a = tmp_path / "out_a"
    out_b = tmp_path / "out_b"

    report = ld.build_laya_dataset(dataset, out_a)
    ld.build_laya_dataset(dataset, out_b)

    fold1_train = read_jsonl(out_a / "fold_1_train.jsonl")
    fold1_valid = read_jsonl(out_a / "fold_1_valid.jsonl")
    assert [c["expected"]["outcome"] for c in fold1_train] == ["win", "loss"]
    assert [c["expected"]["outcome"] for c in fold1_valid] == ["unsellable"]
    assert fold1_train[0]["state"].startswith("token_name=Evil Token; token_symbol=TOK; pair=p0")
    assert set(fold1_train[0]["questions"]) == {ld.QUESTION_ID}
    assert fold1_train[0]["questions"][ld.QUESTION_ID]["type"] == "choice"
    assert set(fold1_train[0]["questions"][ld.QUESTION_ID]["criteria"]) == set(
        ld.TRAIN_CLASSES
    )

    # Embargo rows absent from folds.parquet are not invented; unknown/no_fill are excluded.
    fold1 = report["folds"]["1"]
    assert fold1["train"]["items"] == 2
    assert fold1["train"]["with_text"] == 2
    assert fold1["train"]["excluded"] == {"no_fill": 1, "unknown": 0}
    assert fold1["valid"]["items"] == 1
    assert fold1["valid"]["excluded"] == {"no_fill": 0, "unknown": 1}
    assert fold1["train"]["classes"] == {"win": 1, "loss": 1, "unsellable": 0}
    assert report["excluded"] == {"no_fill": 1, "unknown": 1}
    assert set(p.name for p in out_a.glob("*.jsonl")) == {
        "fold_1_train.jsonl",
        "fold_1_valid.jsonl",
        "fold_2_train.jsonl",
        "fold_2_valid.jsonl",
    }
    for name in sorted(p.name for p in out_a.glob("*.jsonl")):
        assert (out_a / name).read_bytes() == (out_b / name).read_bytes()


def test_no_fill_and_unknown_never_reach_jsonl_and_missing_text_fails(tmp_path):
    dataset = write_synthetic(tmp_path / "dataset")
    out = tmp_path / "out"
    ld.build_laya_dataset(dataset, out)
    states = [
        c["state"]
        for path in out.glob("*.jsonl")
        for c in read_jsonl(path)
    ]
    assert all("token_name=Unknown" not in s for s in states)
    assert any(f"token_name={'A' * ld.TEXT_CAP};" in s for s in states)
    assert all("A" * (ld.TEXT_CAP + 1) not in s for s in states)
    assert all("\u0000" not in s and "\n" not in s for s in states)

    # A trainable row without token text stays in the JSONL, counted as without text.
    missing_text_item = write_raw(
        tmp_path / "missing_text_item",
        classes=["win", "loss"],
        names=[None, "Named"],
        symbols=[None, "NAM"],
        fold_rows=[(1, 0, "train"), (1, 1, "train")],
    )
    report = ld.build_laya_dataset(missing_text_item, tmp_path / "out_missing_item")
    assert report["folds"]["1"]["train"]["items"] == 2
    assert report["folds"]["1"]["train"]["with_text"] == 1
    cases = read_jsonl(tmp_path / "out_missing_item" / "fold_1_train.jsonl")
    assert "token_name=<missing>; token_symbol=<missing>" in cases[0]["state"]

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


def test_cli_prints_counts(tmp_path, capsys):
    dataset = write_synthetic(tmp_path / "dataset")
    out = tmp_path / "out"
    assert ld.main(["--dataset", str(dataset), "--out", str(out)]) == 0
    report = json.loads(capsys.readouterr().out)
    assert report["folds"]["1"]["train"]["items"] == 2
    assert report["folds"]["1"]["train"]["with_text"] == 2
