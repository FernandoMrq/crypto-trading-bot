"""Offline day-trade model on Binance spot candles, tested by market scenario.

The protocol is in ``.docs/research/daytrade-scenarios.md``. ``select`` reads data up to
2026-10 only and freezes one model; ``test`` scores that frozen model on November and
December 2026. Decisions use closed 1m bars; entry and exit are the open of the next 1s bar.

    uv run python daytrade.py select
    uv run python daytrade.py test
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import zipfile
from datetime import UTC, date, datetime
from pathlib import Path

import lightgbm as lgb
import numpy as np
import pyarrow as pa
import pyarrow.csv as pacsv

ROOT = Path(__file__).resolve().parents[1]
CSV_DIR = Path.home() / ".local/share/cryptobot-datasets/binance-1s"
RAW_ROOT = Path.home() / ".local/share/cryptobot"
CACHE = ROOT / ".tmp/daytrade"
OUT = ROOT / "research/artifacts/daytrade"

SYMBOLS = ("BTCUSDT", "ETHUSDT", "SOLUSDT", "XRPUSDT")
HORIZONS = (5, 15, 60)
LEAVES = (15, 63)
TREES = (100, 300)
QUANTILES = (0.98, 0.995, 0.999)
SEED = 7
THREADS = 6
FEE_BPS = 10.0
SLIP_BPS = 1.0
FEE_LEVELS = (0.0, 2.0, 5.0, 7.5, 10.0)
EMBARGO = 60  # minutes, the longest horizon
TRAIN_STEP = 5
DAY = 1440
MIN_SELECT_TRADES, MIN_SELECT_DAYS = 100, 20
MIN_ROW_TRADES, MIN_ROW_DAYS = 30, 5
MIN_VERDICT_TRADES, MIN_VERDICT_DAYS = 100, 20
BOOTSTRAP = 10_000
FOLDS = ("2026-08", "2026-09", "2026-10")
TESTS = {
    "2026-11": (date(2026, 11, 1), date(2026, 12, 1)),
    "2026-12 (1-20)": (date(2026, 12, 1), date(2026, 12, 21)),
}
BASE = date(2025, 6, 1)
BASE_MINUTE = int(datetime(2025, 6, 1, tzinfo=UTC).timestamp()) // 60
SUM_KEYS = ("quote", "trades", "taker")
CSV_COLUMNS = (
    "open_time", "open", "high", "low", "close", "volume", "close_time",
    "quote", "trades", "taker_base", "taker", "ignore",
)  # fmt: skip
READ_COLUMNS = ["open_time", "open", "high", "low", "close", "quote", "trades", "taker"]


def minute_of(day: date) -> int:
    return (day - BASE).days * DAY


def month_start(month: str) -> date:
    return date.fromisoformat(f"{month}-01")


def next_month(day: date) -> date:
    return date(day.year + day.month // 12, day.month % 12 + 1, 1)


def months(first: str, last: str) -> list[str]:
    out, day = [], month_start(first)
    while day <= month_start(last):
        out.append(day.strftime("%Y-%m"))
        day = next_month(day)
    return out


# ---------------------------------------------------------------- data


def aggregate(cols: dict[str, np.ndarray], one_second: bool) -> dict[str, np.ndarray]:
    """1m bars from time-ordered 1s or 1m rows.

    A second without trades repeats the previous close, a price nobody could trade, so it is
    left out of open, high and low (as in Binance's own 1m bars). ``open_at[i, d]`` is the
    first traded price at or after second d of minute i.
    """
    t = cols["open_time"].astype(np.int64)
    seconds = t // (1_000_000 if t[0] > 10**14 else 1_000)
    if np.any(np.diff(seconds) <= 0):
        raise ValueError("rows are not in strict time order")
    minute = seconds // 60 - BASE_MINUTE
    starts = np.flatnonzero(np.r_[True, np.diff(minute) != 0])
    ends = np.r_[starts[1:], len(minute)] - 1
    if one_second and np.any(ends - starts != 59):
        raise ValueError("a minute does not have its 60 one-second rows")
    traded = cols["trades"] > 0
    rows = np.flatnonzero(traded)
    following = rows[np.minimum(np.searchsorted(rows, np.arange(len(t))), len(rows) - 1)]
    first_trade = cols["open"][following]
    quiet = np.add.reduceat(traded.astype(np.int64), starts) == 0
    bars = {"minute": minute[starts], "close": cols["close"][ends]}
    stale = cols["open"][starts]
    bars["open"] = np.where(quiet, stale, first_trade[starts])
    for key, func in (("high", np.fmax), ("low", np.fmin)):
        value = func.reduceat(np.where(traded, cols[key], np.nan), starts)
        bars[key] = np.where(quiet, stale, value)
    for key in SUM_KEYS:
        bars[key] = np.add.reduceat(cols[key].astype(np.float64), starts)
    bars["open_at"] = (
        np.stack([first_trade[starts + d] for d in range(6)], axis=1)
        if one_second
        else np.full((len(starts), 6), np.nan)
    )
    return bars


def read_klines(source) -> dict[str, np.ndarray]:
    table = pacsv.read_csv(
        source,
        read_options=pacsv.ReadOptions(column_names=list(CSV_COLUMNS)),
        convert_options=pacsv.ConvertOptions(include_columns=READ_COLUMNS),
    )
    return {
        name: table[name].to_numpy().astype(np.int64 if name == "open_time" else np.float64)
        for name in READ_COLUMNS
    }


def archive_index() -> dict[str, dict]:
    """Archive zip name -> manifest entry. The collector appends while this reads."""
    out = {}
    with (RAW_ROOT / "manifest.jsonl").open() as manifest:
        for line in manifest:
            if '"kline-archive-zip"' not in line or not line.endswith("\n"):
                continue
            entry = json.loads(line)
            out[entry["source_revision"]] = entry
    return out


def read_zip(entry: dict) -> dict[str, np.ndarray]:
    blob = (RAW_ROOT / entry["path"]).read_bytes()
    if hashlib.sha256(blob).hexdigest() != entry["sha256"]:
        raise ValueError(f"{entry['source_revision']}: archive does not match its manifest hash")
    with zipfile.ZipFile(io.BytesIO(blob)) as archive:
        (name,) = archive.namelist()
        return read_klines(io.BytesIO(archive.read(name)))


def sources(symbol: str, last: str) -> list[tuple[str, str]]:
    """(kind, name) of every file from 2025-06 to the last month, in time order."""
    out = [("zip1m", f"{symbol}-1m-{m}.zip") for m in months("2025-06", "2026-05")]
    out += [("csv1s", f"{symbol}-1s-{m}.csv") for m in months("2026-06", min(last, "2026-11"))]
    if last >= "2026-12":
        out += [("zip1s", f"{symbol}-1s-2026-12-{d:02d}.zip") for d in range(1, 21)]
    return out


def load(symbol: str, last: str, index: dict) -> dict[str, np.ndarray]:
    parts = []
    for kind, name in sources(symbol, last):
        cached = CACHE / f"{name}.npz"
        if not cached.exists():
            if kind == "csv1s":
                cols = read_klines(CSV_DIR / symbol / name)
            else:
                cols = read_zip(index[name])
            CACHE.mkdir(parents=True, exist_ok=True)
            np.savez(cached, **aggregate(cols, one_second=kind != "zip1m"))
        with np.load(cached) as data:
            parts.append({k: data[k] for k in data.files})
    bars = {k: np.concatenate([p[k] for p in parts]) for k in parts[0]}
    if not np.array_equal(bars["minute"], np.arange(len(bars["minute"]))):
        raise ValueError(f"{symbol}: the minute series has a gap or an overlap")
    return bars


def load_all(last: str) -> dict[str, dict[str, np.ndarray]]:
    pa.set_cpu_count(THREADS)
    index = archive_index()
    return {s: load(s, last, index) for s in SYMBOLS}


# ---------------------------------------------------------------- features


def trailing_sum(x: np.ndarray, w: int) -> np.ndarray:
    """Sum of the last w values up to and including each row; NaN until w values exist."""
    total = np.cumsum(np.r_[0.0, x])
    out = np.full(len(x), np.nan)
    out[w - 1 :] = total[w:] - total[:-w]
    return out


def trailing(x: np.ndarray, w: int, func) -> np.ndarray:
    out = np.full(len(x), np.nan)
    out[w - 1 :] = func(np.lib.stride_tricks.sliding_window_view(x, w), axis=1)
    return out


def log_return(close: np.ndarray, w: int) -> np.ndarray:
    out = np.full(len(close), np.nan)
    out[w:] = np.log(close[w:] / close[:-w])
    return out


def shift_to_decision(x: np.ndarray) -> np.ndarray:
    """A decision at the open of bar i may only see bars up to i - 1."""
    return np.r_[np.nan, x[:-1]]


def imbalance(bars: dict, w: int) -> np.ndarray:
    quote = trailing_sum(bars["quote"], w)
    with np.errstate(invalid="ignore", divide="ignore"):
        return (2 * trailing_sum(bars["taker"], w) - quote) / quote


def features(bars: dict, btc: dict, symbol_id: int) -> tuple[list[str], np.ndarray]:
    close = bars["close"]
    one = log_return(close, 1)
    one[0] = 0.0
    f: dict[str, np.ndarray] = {}
    for w in (1, 5, 15, 60, 240, DAY):
        f[f"ret_{w}"] = log_return(close, w)
    day_vol = np.sqrt(trailing_sum(one**2, DAY) / DAY)
    f["vol_day"] = day_vol
    with np.errstate(invalid="ignore", divide="ignore"):
        for w in (15, 60):
            f[f"vol_{w}_rel"] = np.sqrt(trailing_sum(one**2, w) / w) / day_vol
            high = trailing(bars["high"], w, np.max)
            low = trailing(bars["low"], w, np.min)
            f[f"range_{w}"] = (high - low) / close
            f[f"range_pos_{w}"] = (close - low) / (high - low)
        for key in ("quote", "trades"):
            per_minute = trailing_sum(bars[key], DAY) / DAY
            for w in (1, 5, 60):
                f[f"{key}_{w}_rel"] = trailing_sum(bars[key], w) / w / per_minute
    for w in (1, 5, 15, 60):
        f[f"imbalance_{w}"] = imbalance(bars, w)
    for w in (1, 5, 15, 60):
        f[f"btc_ret_{w}"] = log_return(btc["close"], w)
    for w in (5, 60):
        f[f"btc_imbalance_{w}"] = imbalance(btc, w)
    for w in (15, 60):
        f[f"vs_btc_{w}"] = f[f"ret_{w}"] - f[f"btc_ret_{w}"]
    f = {k: shift_to_decision(v) for k, v in f.items()}
    minute = bars["minute"]
    f["minute_of_day"] = (minute % DAY).astype(np.float64)
    f["weekday"] = ((minute // DAY + BASE.weekday()) % 7).astype(np.float64)
    f["symbol"] = np.full(len(minute), symbol_id, dtype=np.float64)
    return list(f), np.column_stack(list(f.values())).astype(np.float32)


def forward_return(opens: np.ndarray, h: int) -> np.ndarray:
    out = np.full(len(opens), np.nan)
    out[:-h] = opens[h:] / opens[:-h] - 1
    return out


def train_rows(n: int, h: int, end: int) -> np.ndarray:
    """Every TRAIN_STEP-th decision whose label ends an embargo before ``end``."""
    return np.arange(DAY + 1, min(n, end - h - EMBARGO + 1), TRAIN_STEP)


# ---------------------------------------------------------------- trading


def net_return(entry, exit_, cost_bps: float):
    c = cost_bps / 1e4
    return exit_ * (1 - c) / (entry * (1 + c)) - 1


def pick_entries(signal: np.ndarray, h: int, start: int, end: int) -> np.ndarray:
    """Non-overlapping entries in [start, end) whose exit also falls before ``end``."""
    taken, free = [], start
    for i in np.flatnonzero(signal[start : end - h]) + start:
        if i >= free:
            taken.append(i)
            free = i + h
    return np.array(taken, dtype=np.int64)


def make_trades(data: dict, signals: dict, h: int, start: int, end: int, delay: int = 0) -> dict:
    """Trade table for the four symbols; ``gross`` is exit open over entry open, minus one."""
    parts = []
    for sid, symbol in enumerate(SYMBOLS):
        i = pick_entries(signals[symbol], h, start, end)
        price = data[symbol]["open"] if delay == 0 else data[symbol]["open_at"][:, delay]
        parts.append((i, np.full(len(i), sid), price[i + h] / price[i] - 1))
    i, sid, gross = (np.concatenate(x) for x in zip(*parts, strict=True))
    if not np.all(np.isfinite(gross)):
        raise ValueError("a trade has no execution price")
    return {"i": i, "sid": sid, "gross": gross, "h": h}


def net_of(trades: dict, fee: float, slip: float) -> np.ndarray:
    return net_return(1.0, 1.0 + trades["gross"], fee + slip)


def max_drawdown(returns_in_exit_order: np.ndarray) -> float:
    equity = np.cumsum(np.r_[0.0, returns_in_exit_order])
    return float(np.max(np.maximum.accumulate(equity) - equity))


def day_interval(net: np.ndarray, day: np.ndarray, days: np.ndarray) -> tuple[float, float]:
    """95% interval of the mean per trade, resampling whole UTC days of the scenario."""
    index = np.searchsorted(days, day)
    total = np.bincount(index, weights=net, minlength=len(days))
    count = np.bincount(index, minlength=len(days))
    draw = np.random.default_rng(SEED).integers(0, len(days), size=(BOOTSTRAP, len(days)))
    n = count[draw].sum(axis=1)
    mean = total[draw].sum(axis=1)[n > 0] / n[n > 0]
    low, high = np.percentile(mean, [2.5, 97.5])
    return float(low), float(high)


def stats(
    trades: dict,
    mask: np.ndarray,
    days: np.ndarray,
    available_minutes: int,
    fee: float = FEE_BPS,
    slip: float = SLIP_BPS,
    weight: float = 1 / len(SYMBOLS),
) -> dict:
    i, net = trades["i"][mask], net_of(trades, fee, slip)[mask]
    out = {"n": int(len(net)), "trade_days": int(len(np.unique(i // DAY)))}
    out["exposure"] = len(net) * trades["h"] / available_minutes if available_minutes else 0.0
    if not len(net):
        return out
    out["net_bps"] = float(net.mean() * 1e4)
    out["total_pct"] = float(net.sum() * weight * 100)
    out["win"] = float(np.mean(net > 0))
    out["drawdown_pct"] = max_drawdown(net[np.argsort(i, kind="stable")] * weight) * 100
    low, high = day_interval(net, i // DAY, days)
    out["low_bps"], out["high_bps"] = low * 1e4, high * 1e4
    return out


def cell(s: dict) -> str:
    """Markdown cells: n, net bps per trade, interval, win rate, drawdown, exposure."""
    if not s["n"]:
        return f"0 | insufficient data | - | - | - | {s['exposure']:.2%}"
    small = s["n"] < MIN_ROW_TRADES or s["trade_days"] < MIN_ROW_DAYS
    interval = (
        "insufficient data" if small else f"[{s['low_bps']:+.1f}, {s['high_bps']:+.1f}]"
    )
    return (
        f"{s['n']} | {s['net_bps']:+.1f} | {interval} | {s['win']:.1%} | "
        f"{s['drawdown_pct']:.2f}% | {s['exposure']:.2%}"
    )


HEADER = "n | net bps/trade | 95% interval | win rate | max DD | exposure"


def table(first: str, rows: list[tuple[str, str]]) -> list[str]:
    cols = f"| {first} | {HEADER} |"
    return [cols, "|" + "---|" * (cols.count("|") - 1), *(f"| {a} | {b} |" for a, b in rows), ""]


# ---------------------------------------------------------------- scenarios


def day_table(bars: dict) -> dict[str, np.ndarray]:
    n = len(bars["minute"]) // DAY
    opens = bars["open"][: n * DAY : DAY]
    closes = bars["close"][DAY - 1 : n * DAY : DAY]
    ret = np.r_[0.0, np.diff(np.log(bars["close"]))][: n * DAY].reshape(n, DAY)
    return {"ret": closes / opens - 1, "rv": np.sqrt((ret**2).sum(axis=1))}


def extreme_windows(opens: np.ndarray, start: int, end: int, sign: int) -> list[tuple[int, float]]:
    """The 5 largest 60-minute rises (sign 1) or falls (sign -1), at least a day apart."""
    move = opens[start + 60 : end] / opens[start : end - 60] - 1
    found: list[tuple[int, float]] = []
    for k in np.argsort(-sign * move, kind="stable"):
        at = start + int(k)
        if all(abs(at - other) >= DAY for other, _ in found):
            found.append((at, float(move[k])))
            if len(found) == 5:
                break
    return found


def when(minute: int) -> str:
    return datetime.fromtimestamp((minute + BASE_MINUTE) * 60, UTC).strftime("%m-%d %H:%M")


def scenario_report(
    data: dict,
    signals: dict[str, dict],
    h: int,
    periods: list[tuple[int, int]],
    vol_median: dict[str, float],
) -> list[str]:
    """Scenario tables of the model's signals over the periods; baselines as two extra columns."""

    def collect(name: str, delay: int = 0) -> dict:
        parts = [make_trades(data, signals[name], h, a, b, delay) for a, b in periods]
        return {
            "h": h,
            **{k: np.concatenate([p[k] for p in parts]) for k in ("i", "sid", "gross")},
        }

    trades = {name: collect(name) for name in signals}
    days = np.concatenate([np.arange(a // DAY, b // DAY) for a, b in periods])
    per_symbol_day = {s: day_table(data[s]) for s in SYMBOLS}
    n_days = len(per_symbol_day[SYMBOLS[0]]["ret"])
    weekend = (np.arange(n_days) + BASE.weekday()) % 7 >= 5

    # Each scenario is a (symbol, minute) mask; a trade belongs to it by its entry minute.
    n_min = len(data[SYMBOLS[0]]["minute"])
    in_test = np.zeros(n_min, dtype=bool)
    for a, b in periods:
        in_test[a:b] = True
    minute = np.arange(n_min)
    day, hour = minute // DAY, (minute % DAY) // 60

    def by_day(flag) -> np.ndarray:
        return np.stack([flag(s)[day] for s in SYMBOLS]) & in_test

    def by_minute(flag: np.ndarray) -> np.ndarray:
        return np.tile(flag & in_test, (len(SYMBOLS), 1))

    scenarios: list[tuple[str, np.ndarray]] = [("all", by_minute(in_test))]
    ret = {s: per_symbol_day[s]["ret"] for s in SYMBOLS}
    scenarios += [
        ("up day", by_day(lambda s: ret[s] > 0.01)),
        ("flat day", by_day(lambda s: np.abs(ret[s]) <= 0.01)),
        ("down day", by_day(lambda s: ret[s] < -0.01)),
        ("high volatility", by_day(lambda s: per_symbol_day[s]["rv"] > vol_median[s])),
        ("low volatility", by_day(lambda s: per_symbol_day[s]["rv"] <= vol_median[s])),
    ]
    windows = {}
    for label, sign in (("crash", -1), ("spike", 1)):
        mask = np.zeros((len(SYMBOLS), n_min), dtype=bool)
        for sid, s in enumerate(SYMBOLS):
            found = [w for a, b in periods for w in extreme_windows(data[s]["open"], a, b, sign)]
            found = sorted(found, key=lambda w: -sign * w[1])[:5]
            windows[label, s] = found
            for at, _ in found:
                mask[sid, max(at - 60, 0) : at + 120] = True
        scenarios.append((f"{label} windows", mask & in_test))
    scenarios += [
        ("Asia 00-08 UTC", by_minute(hour < 8)),
        ("Europe 08-13 UTC", by_minute((hour >= 8) & (hour < 13))),
        ("US 13-21 UTC", by_minute((hour >= 13) & (hour < 21))),
        ("late 21-24 UTC", by_minute(hour >= 21)),
        ("weekday", by_minute(~weekend[day])),
        ("weekend", by_minute(weekend[day])),
    ]
    for sid, s in enumerate(SYMBOLS):
        mask = np.zeros((len(SYMBOLS), n_min), dtype=bool)
        mask[sid] = in_test
        scenarios.append((s, mask))

    rows = []
    for name, mask in scenarios:
        weight = 1.0 if name in SYMBOLS else 1 / len(SYMBOLS)
        res = {
            k: stats(t, mask[t["sid"], t["i"]], days, int(mask.sum()), weight=weight)
            for k, t in trades.items()
        }
        others = " | ".join(
            f"{res[k]['net_bps']:+.1f} ({res[k]['n']})" if res[k]["n"] else "-"
            for k in ("momentum", "reversion")
        )
        rows.append((name, f"{cell(res['model'])} | {others}"))
    head = f"| scenario | {HEADER} | momentum bps (n) | reversion bps (n) |"
    out = ["#### Scenarios (base cost: 10 + 1 bps per side)", "", head]
    out += ["|" + "---|" * (head.count("|") - 1), *(f"| {a} | {b} |" for a, b in rows), ""]

    model = trades["model"]
    everything = np.ones(len(model["i"]), dtype=bool)
    available = int(in_test.sum()) * len(SYMBOLS)
    cost_rows = [
        (
            f"fee {fee:g} + slippage {SLIP_BPS:g}",
            cell(stats(model, everything, days, available, fee)),
        )
        for fee in FEE_LEVELS
    ]
    cost_rows.insert(0, ("gross", cell(stats(model, everything, days, available, 0, 0))))
    out += ["#### Cost per side (bps)", "", *table("cost", cost_rows)]
    if len(model["gross"]):
        g = float(model["gross"].mean())
        even = g / (2 + g) * 1e4
        out += [
            f"Break-even total cost per side: **{even:.2f} bps** "
            f"(fee {even - SLIP_BPS:.2f} bps after {SLIP_BPS:g} bp slippage). "
            "A negative value means the trades lose even at zero cost.",
            "",
        ]
    stress = [("no delay", cell(stats(model, everything, days, available)))]
    for d in range(1, 6):
        late = collect("model", d)
        stress.append(
            (f"{d} s late", cell(stats(late, np.ones(len(late["i"]), bool), days, available)))
        )
    doubled = stats(model, everything, days, available, slip=2 * SLIP_BPS)
    stress.append(("slippage doubled", cell(doubled)))
    out += ["#### Stress", "", *table("case", stress)]

    out += ["#### Crash and spike windows", ""]
    out += [
        "| kind | symbol | start (UTC) | 60m move | model trades | sum of net bps |",
        "|---|---|---|---|---|---|",
    ]
    net = net_of(model, FEE_BPS, SLIP_BPS)
    for (label, s), found in windows.items():
        for at, move in found:
            hit = (
                (model["sid"] == SYMBOLS.index(s))
                & (model["i"] >= at - 60)
                & (model["i"] < at + 120)
            )
            total = f"{net[hit].sum() * 1e4:+.0f}" if hit.any() else "-"
            out.append(f"| {label} | {s} | {when(at)} | {move:+.2%} | {hit.sum()} | {total} |")
    return [*out, ""]


# ---------------------------------------------------------------- model


def fit(x: np.ndarray, y: np.ndarray, names: list[str], leaves: int, trees: int) -> lgb.Booster:
    params = {
        "objective": "regression",
        "num_leaves": leaves,
        "learning_rate": 0.02,
        "min_data_in_leaf": 2000,
        "bagging_fraction": 0.8,
        "bagging_freq": 1,
        "feature_fraction": 0.8,
        "lambda_l2": 1.0,
        "seed": SEED,
        "deterministic": True,
        "force_row_wise": True,
        "num_threads": THREADS,
        "verbose": -1,
    }
    data = lgb.Dataset(x, y, feature_name=names, categorical_feature=["symbol"])
    return lgb.train(params, data, num_boost_round=trees)


def build(data: dict) -> tuple[list[str], dict[str, np.ndarray]]:
    x = {}
    for sid, s in enumerate(SYMBOLS):
        names, x[s] = features(data[s], data["BTCUSDT"], sid)
    return names, x


def training_set(data: dict, x: dict, h: int, end: int) -> tuple[np.ndarray, np.ndarray]:
    parts_x, parts_y = [], []
    for s in SYMBOLS:
        rows = train_rows(len(x[s]), h, end)
        parts_x.append(x[s][rows])
        parts_y.append(forward_return(data[s]["open"], h)[rows])
    return np.concatenate(parts_x), np.concatenate(parts_y)


def model_signals(pred: dict, threshold: float) -> dict[str, np.ndarray]:
    return {s: (p >= threshold) & (p > 0) for s, p in pred.items()}


def baseline_signals(x: dict, names: list[str], h: int, high: float, low: float) -> dict:
    column = names.index(f"ret_{h}")
    return {
        "momentum": {s: x[s][:, column] >= high for s in SYMBOLS},
        "reversion": {s: x[s][:, column] <= low for s in SYMBOLS},
    }


def thresholds(x_train: np.ndarray, names: list[str], h: int, q: float) -> tuple[float, float]:
    trailing_ret = x_train[:, names.index(f"ret_{h}")]
    high, low = np.nanquantile(trailing_ret, [q, 1 - q])
    return float(high), float(low)


def training_vol_median(data: dict, end: int) -> dict[str, float]:
    return {s: float(np.median(day_table(data[s])["rv"][: end // DAY])) for s in SYMBOLS}


def select() -> None:
    data = load_all(FOLDS[-1])
    names, x = build(data)
    bounds = {
        m: (minute_of(month_start(m)), minute_of(next_month(month_start(m)))) for m in FOLDS
    }
    folds: dict = {}
    collected: dict = {}
    for month, (start, end) in bounds.items():
        for h in HORIZONS:
            x_train, y_train = training_set(data, x, h, start)
            for leaves in LEAVES:
                booster = fit(x_train, y_train, names, leaves, max(TREES))
                for trees in TREES:
                    in_sample = booster.predict(x_train, num_iteration=trees)
                    pred = {}
                    for s in SYMBOLS:
                        pred[s] = np.full(len(x[s]), -np.inf)
                        pred[s][start:end] = booster.predict(x[s][start:end], num_iteration=trees)
                    for q in QUANTILES:
                        key = (h, leaves, trees, q)
                        signal = model_signals(pred, float(np.quantile(in_sample, q)))
                        collected.setdefault(key, []).append(
                            make_trades(data, signal, h, start, end)
                        )
                        rules = baseline_signals(x, names, h, *thresholds(x_train, names, h, q))
                        for rule in rules.values():
                            for symbol in SYMBOLS:
                                rule[symbol][:start] = rule[symbol][end:] = False
                        folds.setdefault(key, []).append({"model": signal, **rules})
                print(f"fold {month} h={h} leaves={leaves} done", flush=True)
    days = np.concatenate([np.arange(a // DAY, b // DAY) for a, b in bounds.values()])
    available = len(days) * DAY * len(SYMBOLS)
    results = []
    for key, parts in collected.items():
        trades = {
            "h": key[0],
            **{k: np.concatenate([p[k] for p in parts]) for k in ("i", "sid", "gross")},
        }
        everything = np.ones(len(trades["i"]), dtype=bool)
        s = stats(trades, everything, days, available)
        monthly = [float(net_of(p, FEE_BPS, SLIP_BPS).mean() * 1e4) if len(p["i"]) else None
                   for p in parts]  # fmt: skip
        gross = float(trades["gross"].mean() * 1e4) if s["n"] else None
        results.append((key, s, monthly, gross))
    eligible = [
        r for r in results
        if r[1]["n"] >= MIN_SELECT_TRADES and r[1]["trade_days"] >= MIN_SELECT_DAYS
    ]  # fmt: skip
    if not eligible:
        raise SystemExit("no configuration has enough trades to be selected: insufficient data")
    best = max(eligible, key=lambda r: r[1]["net_bps"])
    h, leaves, trees, q = best[0]

    end = minute_of(date(2026, 11, 1))
    x_train, y_train = training_set(data, x, h, end)
    booster = fit(x_train, y_train, names, leaves, trees)
    high, low = thresholds(x_train, names, h, q)
    OUT.mkdir(parents=True, exist_ok=True)
    booster.save_model(OUT / "model.txt")
    frozen = {
        "horizon": h,
        "leaves": leaves,
        "trees": trees,
        "quantile": q,
        "threshold": float(np.quantile(booster.predict(x_train), q)),
        "momentum_threshold": high,
        "reversion_threshold": low,
        "vol_median": training_vol_median(data, end),
        "features": names,
        "seed": SEED,
        "training_rows": int(len(y_train)),
        "model_sha256": hashlib.sha256((OUT / "model.txt").read_bytes()).hexdigest(),
    }
    (OUT / "frozen.json").write_text(json.dumps(frozen, indent=2, sort_keys=True) + "\n")

    out = ["### Walk-forward selection (2026-08 to 2026-10, used to choose: not a test)", ""]
    out += [
        "| h | leaves | trees | q | n | gross bps | net bps | 95% interval | net by month |",
        "|---|---|---|---|---|---|---|---|---|",
    ]
    for key, s, monthly, gross in results:
        mark = " **chosen**" if key == best[0] else ""
        by_month = " / ".join("-" if m is None else f"{m:+.1f}" for m in monthly)
        interval = f"[{s['low_bps']:+.1f}, {s['high_bps']:+.1f}]" if s["n"] else "-"
        numbers = f"{gross:+.1f} | {s['net_bps']:+.1f}" if s["n"] else "- | -"
        out.append(
            f"| {key[0]}{mark} | {key[1]} | {key[2]} | {key[3]} | {s['n']} | {numbers} | "
            f"{interval} | {by_month} |"
        )
    positive = sum(1 for r in results if r[1]["n"] and r[1]["net_bps"] > 0)
    out += ["", f"Configurations with positive net: {positive} of {len(results)}.", ""]
    out += [
        f"Frozen: h={h} min, leaves={leaves}, trees={trees}, q={q}, "
        f"threshold={frozen['threshold'] * 1e4:.2f} bps predicted, "
        f"training rows={frozen['training_rows']}, model sha256 `{frozen['model_sha256'][:16]}`.",
        "",
    ]
    (OUT / "select.md").write_text("\n".join(out))
    # Same scenario tables on the validation months: a selection-biased look, not a test.
    merged = {
        name: {s: np.logical_or.reduce([f[name][s] for f in folds[best[0]]]) for s in SYMBOLS}
        for name in ("model", "momentum", "reversion")
    }
    report = scenario_report(data, merged, h, list(bounds.values()), frozen["vol_median"])
    (OUT / "select-scenarios.md").write_text("\n".join(report))
    print("\n".join(out[-4:]))


def rank_correlation(a: np.ndarray, b: np.ndarray) -> float:
    ranks = [np.argsort(np.argsort(v, kind="stable"), kind="stable") for v in (a, b)]
    return float(np.corrcoef(*ranks)[0, 1])


def test() -> None:
    frozen = json.loads((OUT / "frozen.json").read_text())
    if hashlib.sha256((OUT / "model.txt").read_bytes()).hexdigest() != frozen["model_sha256"]:
        raise SystemExit("model.txt is not the frozen model")
    booster = lgb.Booster(model_file=str(OUT / "model.txt"))
    data = load_all("2026-12")
    names, x = build(data)
    if names != frozen["features"]:
        raise SystemExit("features differ from the frozen model")
    h = frozen["horizon"]
    periods = {name: (minute_of(a), minute_of(b)) for name, (a, b) in TESTS.items()}
    first = min(a for a, _ in periods.values())
    pred = {}
    for s in SYMBOLS:
        pred[s] = np.full(len(x[s]), -np.inf)
        pred[s][first:] = booster.predict(x[s][first:], num_threads=THREADS)
    signals = {
        "model": model_signals(pred, frozen["threshold"]),
        **baseline_signals(
            x, names, h, frozen["momentum_threshold"], frozen["reversion_threshold"]
        ),
    }

    out = ["### Test periods, frozen model", ""]
    summary = {}
    for name, (a, b) in periods.items():
        days = np.arange(a // DAY, b // DAY)
        available = (b - a) * len(SYMBOLS)
        rows = [("flat", "0 | +0.0 | - | - | 0.00% | 0.00% | +0.00%")]
        hold = [
            net_return(data[s]["open"][a], data[s]["close"][b - 1], FEE_BPS + SLIP_BPS)
            for s in SYMBOLS
        ]
        summary[name, "hold_pct"] = float(np.mean(hold) * 100)
        path = np.mean([data[s]["close"][a:b] / data[s]["open"][a] for s in SYMBOLS], axis=0)
        peak = np.maximum.accumulate(np.r_[1.0, path])[1:]
        rows.append(
            (
                "buy and hold",
                f"4 | {np.mean(hold) * 1e4:+.1f} | - | {np.mean(np.array(hold) > 0):.0%} | "
                f"{np.max((peak - path) / peak):.2%} | 100.00% | {np.mean(hold):+.2%}",
            )
        )
        for key in ("momentum", "reversion", "model"):
            trades = make_trades(data, signals[key], h, a, b)
            s = stats(trades, np.ones(len(trades["i"]), bool), days, available)
            summary[name, key] = s
            total = f"{s['total_pct']:+.2f}%" if s["n"] else "+0.00%"
            rows.append((key, f"{cell(s)} | {total}"))
        head = f"| {name} | {HEADER} | total return |"
        out += [head, "|" + "---|" * (head.count("|") - 1)]
        out += [*(f"| {a_} | {b_} |" for a_, b_ in rows), ""]
        later = np.concatenate([forward_return(data[s]["open"], h)[a : b - h] for s in SYMBOLS])
        ic = rank_correlation(np.concatenate([pred[s][a : b - h] for s in SYMBOLS]), later)
        out += [
            f"Rank correlation of prediction and {h}m return: {ic:+.4f}. "
            f"Mean {h}m gross return of all decision minutes: {later.mean() * 1e4:+.2f} bps.",
            "",
        ]
    out += ["### Pooled November + December, frozen model", ""]
    out += scenario_report(data, signals, h, list(periods.values()), frozen["vol_median"])

    days = np.concatenate([np.arange(a // DAY, b // DAY) for a, b in periods.values()])
    parts = [make_trades(data, signals["model"], h, a, b) for a, b in periods.values()]
    pooled = {"h": h, **{k: np.concatenate([p[k] for p in parts]) for k in ("i", "sid", "gross")}}
    total = stats(pooled, np.ones(len(pooled["i"]), bool), days, len(days) * DAY * len(SYMBOLS))
    out += [f"**Verdict by the fixed rule: {verdict(total, summary)}**", ""]
    OUT.mkdir(parents=True, exist_ok=True)
    (OUT / "test.md").write_text("\n".join(out))
    print("\n".join(out))


def verdict(pooled: dict, summary: dict) -> str:
    if pooled["n"] < MIN_VERDICT_TRADES or pooled["trade_days"] < MIN_VERDICT_DAYS:
        return "insufficient data"
    for name in TESTS:
        model = summary[name, "model"]
        if not model["n"] or model["net_bps"] <= 0:
            return "no edge"
        # Flat is zero; buy and hold and the rules are compared on total portfolio return.
        others = [summary[name, k].get("total_pct", 0.0) for k in ("momentum", "reversion")]
        others.append(summary[name, "hold_pct"])
        if model["total_pct"] <= max(others):
            return "no edge"
    return "edge survives 10 bps per side" if pooled["low_bps"] > 0 else "no edge"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("command", choices=("select", "test"))
    {"select": select, "test": test}[parser.parse_args().command]()


if __name__ == "__main__":
    main()
