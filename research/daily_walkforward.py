"""Replays each past day as if it were new: a model trained only on earlier days, then that day.

Protocol and results: `.docs/research/daily-walkforward.md`. The recipe is `train_gbt.train`
unchanged; the trades come from `cryptobot replay`.

    uv run python daily_walkforward.py --dataset <dir> --dataset-lat20 <dir> --data <store copy> \
        --bin ../target/release/cryptobot --config ../config --out <dir>

A rerun skips every model and replay that already finished.
"""

from __future__ import annotations

import argparse
import csv
import json
import shutil
import subprocess
import time
from collections import Counter
from concurrent.futures import ProcessPoolExecutor, ThreadPoolExecutor
from dataclasses import replace
from pathlib import Path

import numpy as np

import newcoins_scenarios as ns
import train_gbt as tg

DAY = ns.DAY
FIRST, LAST = "2026-12-01", "2026-12-21"
# Longer than the 30 minute holding limit, so a position opened before midnight can close.
SETTLE = 40 * ns.MINUTE
WORKERS = 8
# name -> (strategy, training labels, latency in blocks, risk engine on)
RUNS = {
    f"model lat{lat} {'risk' if risk else 'norisk'}": ("model_signal", "default", lat, risk)
    for lat in (4, 20, 40, 80)
    for risk in (True, False)
} | {
    "model-trained-lat20 lat40 risk": ("model_signal", "lat20", 40, True),
    "model-trained-lat20 lat40 norisk": ("model_signal", "lat20", 40, False),
    "buy-every lat40 risk": ("buy_every_new_pair", None, 40, True),
    "buy-every lat40 norisk": ("buy_every_new_pair", None, 40, False),
}
PRIMARY = "model lat40 risk"


def days() -> list[str]:
    return [ns.day_of(ms) for ms in range(ns.ms_of(FIRST), ns.ms_of(LAST) + 1, DAY)]


def day_roles(decision_ms: np.ndarray, start: int, embargo: int) -> np.ndarray:
    """1 = train, 2 = calibration block (the day before `start`), 0 = unused.

    Each boundary leaves one embargo, so every label used is closed before `start`.
    """
    roles = np.zeros(len(decision_ms), dtype=np.int8)
    roles[decision_ms < start - DAY - embargo] = 1
    roles[(decision_ms >= start - DAY) & (decision_ms < start - embargo)] = 2
    return roles


def train_day(ds: tg.Dataset, day: str, out: Path) -> None:
    if list(out.glob("*/report.json")):
        return
    roles = day_roles(ds.decision_ms, ns.ms_of(day), ds.embargo_ms)
    tg.train(replace(ds, folds={1: roles}), out, ns.SEED)


_DS: tg.Dataset | None = None


def _load(path: Path) -> None:
    global _DS
    _DS = tg.load_dataset(path)


def _train(job: tuple[str, Path]) -> None:
    train_day(_DS, *job)


def replay(args: argparse.Namespace, name: str, day: str) -> None:
    strategy, labels, latency, risk = RUNS[name]
    out = args.out / "runs" / name.replace(" ", "_") / day
    if list(out.glob("*/metrics.json")):
        return
    shutil.rmtree(out, ignore_errors=True)
    start = ns.ms_of(day)
    command = [
        "nice", str(args.bin), "replay", "--strategy", strategy, "--latency", str(latency),
        "--from", str(start), "--to", str(start + DAY + SETTLE),
        "--data-dir", str(args.data), "--config-dir", str(args.config), "--runs-dir", str(out),
    ]  # fmt: skip
    if not risk:
        command.append("--diagnostic-no-risk")
    if labels:
        (model,) = (args.out / "models" / labels / day).glob("*/fold_1")
        command += ["--model-dir", str(model)]
    done = subprocess.run(command, capture_output=True, text=True)
    if done.returncode:
        raise RuntimeError(f"{name} {day}: {done.stderr[-800:]}")


def day_trades(rows: list[dict], end_ms: int) -> tuple[list[float], Counter]:
    """Net BNB of each pair first bought before `end_ms`, and why buys were refused.

    A position still open at the end counts as a total loss.
    """
    pnl: dict[str, int] = {}
    held: dict[str, int] = {}
    refused: Counter = Counter()
    for r in rows:
        pair, buy = r["pair"], r["side"] == "buy"
        if buy and pair not in pnl and int(r["time_ms"]) >= end_ms:
            continue
        if r["outcome"].startswith("rejected"):
            refused[r["outcome"].rsplit(": ", 1)[-1]] += buy
            continue
        if not buy and pair not in pnl:
            continue
        pnl[pair] = pnl.get(pair, 0) + int(r["pnl_wei"])
        if buy and r["outcome"] == "filled":
            held[pair] = held.get(pair, 0) + int(r["amount_in_wei"])
        elif not buy and r["outcome"] in ("filled", "unsellable", "rugged"):
            held[pair] = 0
    return [(pnl[p] - held.get(p, 0)) / 1e18 for p in pnl], refused


def report(out: Path) -> dict:
    result = {}
    for name in RUNS:
        nets, labels, per_day, refused = [], [], {}, Counter()
        for day in days():
            (path,) = (out / "runs" / name.replace(" ", "_") / day).glob("*/trades.csv")
            with path.open() as f:
                net, why = day_trades(list(csv.DictReader(f)), ns.ms_of(day) + DAY)
            nets += net
            labels += [day] * len(net)
            refused += why
            wins = sum(v > 0 for v in net)
            per_day[day] = {"n": len(net), "wins": wins, "net": sum(net), "refused": dict(why)}
        totals = [d["net"] for d in per_day.values() if d["n"]]
        result[name] = {
            **ns.summarize(np.array(nets), np.array(labels)),
            "days_up": sum(t > 0 for t in totals),
            "days_down": sum(t <= 0 for t in totals),
            "worst_day": min(totals, default=0.0),
            "refused": dict(refused),
            "per_day": per_day,
        }
    return result


def markdown(result: dict) -> str:
    lines = [
        "| Run | n | Net per buy, mBNB [95% CI] | Total BNB | Win | Days up/down | Worst day |",
        "|---|---|---|---|---|---|---|",
    ]
    for name, r in result.items():
        days_text = f"{r['days_up']}/{r['days_down']}"
        lines.append(f"| {name} | {ns.cell(r)} | {days_text} | {r['worst_day']:+.4f} |")
    shown = [PRIMARY, "model lat40 norisk", "model lat4 norisk", "buy-every lat40 norisk"]
    lines += ["", "| Day | " + " | ".join(f"{s}: n, win, net BNB" for s in shown) + " |"]
    lines.append("|---" * (len(shown) + 1) + "|")
    for day in days():
        cells = []
        for s in shown:
            d = result[s]["per_day"][day]
            cells.append(f"{d['n']}, {d['wins'] / d['n']:.2f}, {d['net']:+.4f}" if d["n"] else "0")
        lines.append(f"| {day} | " + " | ".join(cells) + " |")
    return "\n".join(lines) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    for flag in ("dataset", "dataset-lat20", "data", "bin", "config", "out"):
        parser.add_argument(f"--{flag}", type=Path, required=True)
    args = parser.parse_args()
    began = time.monotonic()
    for labels, path in (("default", args.dataset), ("lat20", args.dataset_lat20)):
        jobs = [(d, args.out / "models" / labels / d) for d in days()]
        with ProcessPoolExecutor(WORKERS, initializer=_load, initargs=(path,)) as pool:
            list(pool.map(_train, jobs))
        print(f"{time.monotonic() - began:.0f}s models {labels}", flush=True)
    # The primary run finishes first, so an interrupted battery still answers the question.
    for name in sorted(RUNS, key=lambda n: n != PRIMARY):
        with ThreadPoolExecutor(WORKERS) as pool:
            list(pool.map(lambda d, n=name: replay(args, n, d), days()))
        print(f"{time.monotonic() - began:.0f}s {name}", flush=True)
    result = report(args.out)
    (args.out / "report.json").write_text(json.dumps(result, indent=1) + "\n")
    (args.out / "tables.md").write_text(markdown(result))
    print(markdown(result))


if __name__ == "__main__":
    main()
