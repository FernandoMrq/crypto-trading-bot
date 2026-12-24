"""Day-trade intraday learner on 30 USD-M futures.

Protocol (fixed before any model result): ``.docs/research/daytrade-futures-ml.md``.

Data: 5-minute futures candles, daily metrics files (open interest, long/short ratios, taker
long/short ratio) and funding rates for the monthly 30-coin universe, 2022-01-01 to 2023-12-31;
December 2021 only warms up features. The sealed period 2024-01-01 to 2025-05-31 is never read.

The work is in three steps, kept separate so tests can exercise each piece:

    build()        read the zips, cache per-symbol hourly features
    dataset()      add cross-sectional features, labels and execution columns
    walk_forward() train each quarter on earlier rows, predict the following quarter, trade

Usage:
    uv run python daytrade_futures.py build
    uv run python daytrade_futures.py run
"""

from __future__ import annotations

import csv
import io
import sys
import warnings
import zipfile
from concurrent.futures import ProcessPoolExecutor
from datetime import UTC, date, datetime, timedelta
from pathlib import Path

import lightgbm as lgb
import numpy as np

import ranking
import robots as r

ROOT = Path(__file__).resolve().parents[1]
FUT = Path.home() / ".local/share/cryptobot-datasets/binance-um-30-dev"
DAILY = Path.home() / ".local/share/cryptobot-datasets/binance-um-1d-dev"
CACHE = ROOT / ".tmp/fut_intraday"

START = date(2021, 12, 1)
FIRST_DAY = date(2022, 1, 1)
LAST_DAY = date(2024, 1, 1)  # exclusive
FIRST_BAR = (FIRST_DAY - START).days * 288  # 8928
N_BARS = (LAST_DAY - START).days * 288  # 219168
H_COUNT = (N_BARS - 1 - 96 - FIRST_BAR) // 12 + 1  # 17512 decision hours
T0 = int(datetime(START.year, START.month, START.day, tzinfo=UTC).timestamp())
HOLD = 96  # 8 h in 5-minute bars
BAR_MINUTES = 5
SEED = 7
THREADS = 6
COST_CHEAP, COST_DEAR = 0.0008, 0.0011  # per side, ranks 1-15 and 16-30
STRESS = 0.0015  # per side
SLOTS = (0, 8, 16)  # UTC hours
PASS_TRADES = 2000
TRAIN_START = date(2022, 1, 1)
FOLDS = [(2022, 7), (2022, 10), (2023, 1), (2023, 4), (2023, 7), (2023, 10), (2024, 1)]

# Own feature names in the order returned by ``own_features`` (36).
OWN_NAMES = [
    "ret_1", "ret_3", "ret_6", "ret_12", "ret_36", "ret_96", "ret_288", "ret_2016",
    "vol_12", "vol_96", "vol_288", "vol_ratio",
    "range_12", "range_96", "range_pos_12", "range_pos_96",
    "quote_12_rel", "quote_96_rel", "count_12_rel", "count_96_rel",
    "taker_12", "taker_96", "taker_diff",
    "oi_chg_6", "oi_chg_12", "oi_chg_96", "oi_chg_288", "oi_level_288",
    "fund_last", "fund_sum7d",
    "ls_top", "ls_top_chg_96", "ls_all", "ls_all_chg_96", "taker_ls", "taker_ls_mean_96",
]  # fmt: skip

# Cross-sectional raw columns used by market features and ranks (names in OWN_NAMES).
MARKET_COLS = ["ret_12", "ret_96", "ret_288", "vol_288"]
RANK_COLS = [
    "ret_12", "ret_96", "ret_288", "vol_96", "quote_96_rel", "taker_96",
    "oi_chg_96", "oi_chg_288", "fund_last", "ls_all", "ls_top", "taker_ls",
]  # fmt: skip

MARKET_NAMES = [
    "mean_ret_12", "mean_ret_96", "mean_ret_288", "rel_12", "rel_96", "rel_288",
    "breadth_96", "breadth_288", "mean_vol_288",
]  # fmt: skip
RANK_NAMES = [f"rank_{c}" for c in RANK_COLS]
TIME_NAMES = ["hour_sin", "hour_cos", "weekday"]
NAMES = OWN_NAMES + MARKET_NAMES + RANK_NAMES + TIME_NAMES


# ---------------------------------------------------------------- loading


def rows(path: Path):
    with zipfile.ZipFile(path) as archive:
        name = archive.namelist()[0]
        with archive.open(name) as handle:
            yield from csv.reader(io.TextIOWrapper(handle))


def num(text: str) -> float:
    try:
        value = float(text)
    except (TypeError, ValueError):
        return np.nan
    return value


def ffill(x: np.ndarray, limit: int) -> np.ndarray:
    """Forward-fill missing values for at most ``limit`` consecutive steps."""
    out = x.astype(np.float64, copy=True)
    missing = ~np.isfinite(out)
    if not missing.any():
        return out
    idx = np.where(~missing, np.arange(len(out)), -1)
    idx = np.maximum.accumulate(idx)
    filled = np.where(idx >= 0, out[np.maximum(idx, 0)], np.nan)
    out[missing] = np.where(np.arange(len(out))[missing] - idx[missing] <= limit,
                            filled[missing], np.nan)
    return out


def lag1(x: np.ndarray) -> np.ndarray:
    out = np.full(len(x), np.nan)
    out[1:] = x[:-1]
    return out


def trailing_sum(x: np.ndarray, w: int, min_count: int | None = None) -> np.ndarray:
    """Sum of the last w values ending at each row; NaN until enough finite values."""
    valid = np.isfinite(x)
    values = np.where(valid, x, 0.0)
    cs = np.r_[0.0, np.cumsum(values)]
    cc = np.r_[0, np.cumsum(valid.astype(np.int64))]
    out = np.full(len(x), np.nan)
    if len(x) >= w:
        out[w - 1 :] = cs[w:] - cs[:-w]
        if min_count is not None:
            count = cc[w:] - cc[:-w]
            out[w - 1 :][count < min_count] = np.nan
    return out


def trailing_mean(x: np.ndarray, w: int) -> np.ndarray:
    return trailing_sum(x, w, w) / w


def trailing_extreme(x: np.ndarray, w: int, fn) -> np.ndarray:
    out = np.full(len(x), np.nan)
    if len(x) < w:
        return out
    view = np.lib.stride_tricks.sliding_window_view(x, w)
    with np.errstate(all="ignore"):
        out[w - 1 :] = fn(view, axis=1)
    return out


def log_return(x: np.ndarray, w: int) -> np.ndarray:
    out = np.full(len(x), np.nan)
    with np.errstate(invalid="ignore", divide="ignore"):
        out[w:] = np.log(x[w:] / x[:-w])
    return out


def load_bars(symbol: str) -> dict[str, np.ndarray]:
    """Read 5-minute candles, metrics and funding of one symbol into 5-minute arrays."""
    names = ["open", "high", "low", "close", "quote", "count", "taker_quote"]
    bars = {k: np.full(N_BARS, np.nan) for k in names}
    for path in sorted(FUT.glob(f"{symbol}-5m-*.zip")):
        for row in rows(path):
            if not row or not row[0].isdigit():
                continue
            i = (int(row[0]) // 1000 - T0) // 300
            if 0 <= i < N_BARS:
                bars["open"][i] = num(row[1])
                bars["high"][i] = num(row[2])
                bars["low"][i] = num(row[3])
                bars["close"][i] = num(row[4])
                bars["quote"][i] = num(row[7])
                bars["count"][i] = num(row[8])
                bars["taker_quote"][i] = num(row[10])
    met = {k: np.full(N_BARS, np.nan) for k in ("oi", "ls_top", "ls_all", "taker_ls")}
    for path in sorted(FUT.glob(f"{symbol}-metrics-*.zip")):
        for row in rows(path):
            if not row or not row[0][:1].isdigit():
                continue
            stamp = datetime.fromisoformat(row[0]).replace(tzinfo=UTC)
            i = (int(stamp.timestamp()) - T0) // 300
            if 0 <= i < N_BARS:
                oi = num(row[2])
                if np.isfinite(oi) and oi > 0:
                    met["oi"][i] = oi
                for key, col in (("ls_top", 5), ("ls_all", 6), ("taker_ls", 7)):
                    value = num(row[col]) if len(row) > col else np.nan
                    if np.isfinite(value) and value > 0:
                        met[key][i] = value
    fund_event = np.zeros(N_BARS)
    fund_seen = np.zeros(N_BARS, bool)
    for path in sorted(DAILY.glob(f"{symbol}-fundingRate-*.zip")):
        month = path.name.split("-fundingRate-")[1][:-4]
        if not ("2021-12" <= month <= "2023-12"):
            continue
        for row in rows(path):
            if not row or not row[0].isdigit():
                continue
            i = (int(row[0]) // 1000 - T0) // 300
            if 0 <= i < N_BARS:
                rate = num(row[2])
                if np.isfinite(rate):
                    fund_event[i] += rate
                    fund_seen[i] = True
    return {**bars, **met, "fund_event": fund_event, "fund_seen": fund_seen}


def own_features(raw: dict[str, np.ndarray]) -> dict[str, np.ndarray]:
    """The 36 own features at each decision hour (H_COUNT rows)."""
    close = ffill(raw["close"], 12)
    high = ffill(raw["high"], 12)
    low = ffill(raw["low"], 12)

    def hour_slice(x: np.ndarray) -> np.ndarray:
        """Value at the decision bar ending at each hour boundary."""
        return x

    close_h = close
    f: dict[str, np.ndarray] = {}
    for w in (1, 3, 6, 12, 36, 96, 288, 2016):
        f[f"ret_{w}"] = log_return(close_h, w)
    r1 = log_return(close_h, 1)
    r1_sq = np.where(np.isfinite(r1), r1**2, 0.0)
    valid = np.isfinite(r1).astype(np.int64)
    for w in (12, 96, 288):
        s = trailing_sum(r1_sq, w)
        c = trailing_sum(valid.astype(np.float64), w)
        with np.errstate(invalid="ignore", divide="ignore"):
            f[f"vol_{w}"] = np.sqrt(s / w)
        f[f"vol_{w}"] = np.where(c >= w, f[f"vol_{w}"], np.nan)
    with np.errstate(invalid="ignore", divide="ignore"):
        f["vol_ratio"] = f["vol_12"] / f["vol_288"]
    for w in (12, 96):
        hi = trailing_extreme(high, w, np.max)
        lo = trailing_extreme(low, w, np.min)
        rg = (hi - lo) / close_h
        f[f"range_{w}"] = rg
        with np.errstate(invalid="ignore", divide="ignore"):
            f[f"range_pos_{w}"] = (close_h - lo) / (hi - lo)
        q = trailing_sum(np.where(np.isfinite(raw["quote"]), raw["quote"], 0.0), w)
        # trailing_sum treats NaN as 0; require the full window to be present
        q_valid = trailing_sum(np.where(np.isfinite(raw["quote"]), 1.0, 0.0), w)
        q = np.where(q_valid >= w, q, np.nan)
        cts = trailing_sum(np.where(np.isfinite(raw["count"]), raw["count"], 0.0), w)
        cts_valid = trailing_sum(np.where(np.isfinite(raw["count"]), 1.0, 0.0), w)
        cts = np.where(cts_valid >= w, cts, np.nan)
        mean_q = trailing_mean(raw["quote"], 288)
        mean_c = trailing_mean(raw["count"], 288)
        with np.errstate(invalid="ignore", divide="ignore"):
            f[f"quote_{w}_rel"] = q / w / mean_q
            f[f"count_{w}_rel"] = cts / w / mean_c
        taker = trailing_sum(np.where(np.isfinite(raw["taker_quote"]), raw["taker_quote"], 0.0), w)
        tk_valid = trailing_sum(np.where(np.isfinite(raw["taker_quote"]), 1.0, 0.0), w)
        taker = np.where(tk_valid >= w, taker, np.nan)
        with np.errstate(invalid="ignore", divide="ignore"):
            f[f"taker_{w}"] = taker / q
    f["taker_diff"] = f["taker_12"] - f["taker_96"]

    oi = lag1(ffill(raw["oi"], 12))
    with np.errstate(invalid="ignore", divide="ignore"):
        for w in (6, 12, 96, 288):
            f[f"oi_chg_{w}"] = np.log(oi / lag_series(oi, w))
        f["oi_level_288"] = np.log(oi / trailing_mean(oi, 288))
    for key in ("ls_top", "ls_all"):
        x = lag1(ffill(raw[key], 12))
        f[key] = np.where(x > 0, x, np.nan)
        with np.errstate(invalid="ignore", divide="ignore"):
            f[f"{key}_chg_96"] = np.log(x / lag_series(x, 96))
    tls = lag1(ffill(raw["taker_ls"], 12))
    f["taker_ls"] = np.where(tls > 0, tls, np.nan)
    f["taker_ls_mean_96"] = trailing_mean(f["taker_ls"], 96)

    event = raw["fund_event"]
    seen = raw["fund_seen"]
    idx = np.maximum.accumulate(np.where(seen, np.arange(N_BARS), -1))
    known = np.where(idx >= 0, event[np.maximum(idx, 0)], np.nan)
    f["fund_last"] = known
    f["fund_sum7d"] = trailing_sum(event, 2016, 0)
    return f


def lag_series(x: np.ndarray, w: int) -> np.ndarray:
    out = np.full(len(x), np.nan)
    out[w:] = x[:-w]
    return out


def hour_index() -> np.ndarray:
    """Global bar index of the decision bar (the 5-minute bar ending at the hour boundary)."""
    return FIRST_BAR + 12 * np.arange(H_COUNT) - 1


def entry_exit_columns(raw: dict[str, np.ndarray]) -> dict[str, np.ndarray]:
    """Execution columns at each decision hour: raw entry/exit and funding during the hold."""
    h = np.arange(H_COUNT)
    entry_idx = FIRST_BAR + 12 * h
    exit_idx = entry_idx + HOLD
    op = raw["open"]
    cl = raw["close"]
    entry = op[entry_idx]
    exit_raw = np.where(exit_idx < N_BARS, op[np.minimum(exit_idx, N_BARS - 1)], np.nan)
    # last completed close before exit (bars entry+1 .. exit-1), used only if exit open is missing
    last_close = np.full(H_COUNT, np.nan)
    bad = ~np.isfinite(exit_raw)
    for k in np.flatnonzero(bad):
        a = entry_idx[k] + 1
        b = min(exit_idx[k], N_BARS) - 1
        if b >= a:
            seg = cl[a : b + 1]
            ok = np.flatnonzero(np.isfinite(seg))
            if len(ok):
                last_close[k] = seg[ok[-1]]
    with np.errstate(invalid="ignore", divide="ignore"):
        fwd = np.log(exit_raw / entry)
    event = raw["fund_event"]
    cs = np.r_[0.0, np.cumsum(event)]
    funding = np.zeros(H_COUNT)
    ok = exit_idx < N_BARS
    # settlements strictly after entry (index entry+1..exit), matching crowded.py
    funding[ok] = cs[exit_idx[ok] + 1] - cs[entry_idx[ok] + 1]
    return {
        "entry": entry,
        "exit_raw": exit_raw,
        "last_close": last_close,
        "fwd": fwd,
        "funding": funding,
    }


def cache_symbol(symbol: str) -> str:
    raw = load_bars(symbol)
    f = own_features(raw)
    ex = entry_exit_columns(raw)
    out = CACHE / "symbols" / f"{symbol}.npz"
    out.parent.mkdir(parents=True, exist_ok=True)
    arrays = {name: np.asarray(f[name][hour_index()], dtype=np.float32) for name in OWN_NAMES}
    for name in ("entry", "exit_raw", "last_close", "funding"):
        arrays[name] = ex[name].astype(np.float64)
    arrays["fwd"] = ex["fwd"].astype(np.float32)
    np.savez(out, **arrays)
    return symbol


# ---------------------------------------------------------------- dataset


def universe_plan():
    """Monthly 30-coin universe and cost tier from daily futures data (2022-2023 only)."""
    seg = r.load(DAILY)[0]
    bad = sorted(ranking.INDEXES | set(r.ORIGINAL))
    allowed_all = r.universe(seg, bad)
    days = seg["days"]
    first = days.index(FIRST_DAY)
    last = days.index(date(2023, 12, 31))
    # symbols that are in the universe on at least one day of 2022-2023
    cols_by_sym: dict[str, list[int]] = {}
    for j, s in enumerate(seg["symbols"]):
        cols_by_sym.setdefault(s, []).append(j)
    active = sorted(
        {s for s, js in cols_by_sym.items() if allowed_all[first : last + 1][:, js].any()}
    )
    symbols = active
    quote = np.full((len(days), len(symbols)), np.nan)
    allowed = np.zeros((len(days), len(symbols)), bool)
    for col, s in enumerate(symbols):
        js = cols_by_sym[s]
        allowed[:, col] = allowed_all[:, js].any(axis=1)
        with np.errstate(all="ignore"):
            quote[:, col] = np.nanmedian(seg["quote"][:, js], axis=1)
    # monthly universe and cost tier
    cost_days = np.full((last - first + 1, len(symbols)), np.nan)
    month_starts = [i for i in range(first, last + 1) if days[i].day == 1]
    for k, i in enumerate(month_starts):
        end = month_starts[k + 1] if k + 1 < len(month_starts) else last + 1
        if days[i].month == 1:
            prev_year, prev_month = days[i].year - 1, 12
        else:
            prev_year, prev_month = days[i].year, days[i].month - 1
        prev = [
            j for j in range(i - 40, i)
            if days[j].year == prev_year and days[j].month == prev_month
        ]
        members = np.flatnonzero(allowed[i, :])
        if len(members) == 0 or not prev:
            continue
        with np.errstate(all="ignore"):
            median = np.nanmedian(np.where(np.isfinite(quote[prev]), quote[prev], np.nan), axis=0)
        median = np.where(np.isfinite(median), median, -1.0)
        order = members[np.argsort(-median[members], kind="stable")]
        ranks = np.full(len(symbols), len(symbols))
        ranks[order] = np.arange(len(order))
        cost_days[i - first : end - first, members] = np.where(
            ranks[members] < 15, COST_CHEAP, COST_DEAR
        )
    allowed_days = allowed[first : last + 1]
    # decision hour -> day of the decision boundary (UTC); hour 0 is 2022-01-01 00:00
    day_idx = np.arange(H_COUNT) // 24
    hours = np.array(
        [datetime(2022, 1, 1, tzinfo=UTC) + timedelta(hours=int(h)) for h in range(H_COUNT)]
    )
    return symbols, allowed_days[day_idx], cost_days[day_idx], hours


def cross_section(own: np.ndarray, allowed_h: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    """Market/rank features and demeaned forward target.

    own: (H, N_SYM, len(OWN_NAMES)); allowed_h: (H, N_SYM).
    Returns X (H, N_SYM, len(NAMES)) without time features and the raw cross-sectional rank block
    plus market block. ``own`` values outside the universe are ignored.
    """
    n_h, n_sym, _ = own.shape
    pos = {name: i for i, name in enumerate(OWN_NAMES)}
    masked = np.where(allowed_h[:, :, None], own, np.nan)
    market = np.full((n_h, len(MARKET_NAMES)), np.nan)
    rets = {w: masked[:, :, pos[f"ret_{w}"]] for w in (12, 96, 288)}
    for k, w in enumerate((12, 96, 288)):
        with np.errstate(all="ignore"):
            market[:, k] = np.nanmean(rets[w], axis=1)
    with np.errstate(all="ignore"):
        market[:, 8] = np.nanmean(masked[:, :, pos["vol_288"]], axis=1)
        for w_i, w in enumerate((96, 288)):
            rw = rets[w]
            market[:, 6 + w_i] = np.nanmean(np.where(np.isfinite(rw), rw > 0, np.nan), axis=1)
    ranks = np.full((n_h, n_sym, len(RANK_COLS)), np.nan)
    for k, name in enumerate(RANK_COLS):
        x = np.where(allowed_h, own[:, :, pos[name]], np.nan)
        for i in range(n_h):
            row = x[i]
            ok = np.isfinite(row)
            n = int(ok.sum())
            if n == 0:
                continue
            vals = np.full(n_sym, np.nan)
            vals[ok] = (np.argsort(np.argsort(row[ok], kind="stable")) + 0.5) / n
            ranks[i, :, k] = vals
    out = np.empty((n_h, n_sym, len(OWN_NAMES) + len(MARKET_NAMES) + len(RANK_COLS)), np.float32)
    out[:, :, : len(OWN_NAMES)] = own
    off = len(OWN_NAMES)
    for k in range(3):
        out[:, :, off + k] = market[:, k, None]
    for k, w in enumerate((12, 96, 288)):
        out[:, :, off + 3 + k] = own[:, :, pos[f"ret_{w}"]] - market[:, k, None]
    for k in (6, 7, 8):
        out[:, :, off + 6 + (k - 6)] = market[:, k, None]
    out[:, :, off + len(MARKET_NAMES) :] = ranks
    return out


def add_time(X: np.ndarray, hours: np.ndarray) -> np.ndarray:
    hh = np.array([h.hour for h in hours], dtype=np.float64)
    wd = np.array([h.weekday() for h in hours], dtype=np.float64)
    out = np.empty((X.shape[0], X.shape[1], X.shape[2] + 3), np.float32)
    out[:, :, : X.shape[2]] = X
    out[:, :, -3] = np.sin(2 * np.pi * hh / 24)[:, None]
    out[:, :, -2] = np.cos(2 * np.pi * hh / 24)[:, None]
    out[:, :, -1] = (wd / 7.0)[:, None]
    return out


def dataset(cache_all: bool = True) -> dict:
    """Assemble features and labels from per-symbol caches (building missing caches)."""
    warnings.filterwarnings("ignore", message="All-NaN slice encountered")
    symbols, allowed_h, cost_h, hours = universe_plan()
    cache = CACHE / "symbols"
    todo = [s for s in symbols if not (cache / f"{s}.npz").exists()]
    if todo:
        with ProcessPoolExecutor(max_workers=6) as pool:
            list(pool.map(cache_symbol, todo))
    own = np.full((H_COUNT, len(symbols), len(OWN_NAMES)), np.nan, np.float32)
    entry = np.full((H_COUNT, len(symbols)), np.nan)
    exit_raw = np.full((H_COUNT, len(symbols)), np.nan)
    last_close = np.full((H_COUNT, len(symbols)), np.nan)
    funding = np.full((H_COUNT, len(symbols)), np.nan)
    fwd = np.full((H_COUNT, len(symbols)), np.nan)
    for j, s in enumerate(symbols):
        with np.load(cache / f"{s}.npz") as z:
            own[:, j] = np.column_stack([z[name] for name in OWN_NAMES])
            entry[:, j] = z["entry"]
            exit_raw[:, j] = z["exit_raw"]
            last_close[:, j] = z["last_close"]
            funding[:, j] = z["funding"]
            fwd[:, j] = z["fwd"]
    X = cross_section(own, allowed_h)
    X = add_time(X, hours)
    # cross-sectional mean of the raw forward 8 h return, over universe coins with a finite label
    warnings.filterwarnings("ignore", message="All-NaN slice encountered")
    with np.errstate(all="ignore"):
        fwd_masked = np.where(allowed_h & np.isfinite(fwd), fwd, np.nan)
        mean_fwd = np.nanmean(fwd_masked, axis=1)
    target = fwd - mean_fwd[:, None]
    return {
        "symbols": symbols,
        "hours": hours,
        "allowed": allowed_h,
        "cost": cost_h,
        "X": X,
        "entry": entry,
        "exit_raw": exit_raw,
        "last_close": last_close,
        "funding": funding,
        "fwd": fwd,
        "target": target,
        "names": NAMES,
    }


# ---------------------------------------------------------------- training and trading


def quarter_bounds(year: int, month: int) -> tuple[int, int]:
    """Hours [start, end) of the quarter that begins at (year, month); month is 1, 4, 7 or 10."""
    start = (date(year, month, 1) - FIRST_DAY).days * 24
    end_month = month + 3
    end_year = year
    if end_month > 12:
        end_month -= 12
        end_year += 1
    end = (date(end_year, end_month, 1) - FIRST_DAY).days * 24
    return start, min(end, H_COUNT)


LGB_PARAMS = dict(
    objective="l2",
    num_leaves=15,
    learning_rate=0.02,
    n_estimators=100,
    min_child_samples=2000,
    subsample=1.0,
    colsample_bytree=1.0,
    reg_lambda=0.0,
    seed=SEED,
    num_threads=THREADS,
    deterministic=True,
    force_col_wise=True,
    verbose=-1,
)


def _valid_features(ds: dict, start: int, end: int) -> np.ndarray:
    """Universe rows with price-based features present (missing metrics are left to LightGBM)."""
    i_ret = OWN_NAMES.index("ret_12")
    i_vol = OWN_NAMES.index("vol_288")
    feats = ds["X"][start:end]
    return (
        ds["allowed"][start:end]
        & np.isfinite(feats[:, :, i_ret])
        & np.isfinite(feats[:, :, i_vol])
        & np.isfinite(ds["entry"][start:end])
    )


def training_mask(ds: dict, train_end_hour: int) -> np.ndarray:
    """Rows allowed for a model whose last label must end by ``train_end_hour`` (8 h embargo)."""
    target = ds["target"]
    ok_h = np.arange(len(target)) + 8 <= train_end_hour
    return _valid_features(ds, 0, len(target)) & ok_h[:, None] & np.isfinite(target)


def fit_model(ds: dict, train_end_hour: int) -> lgb.LGBMRegressor:
    """Train on rows from 2022-01-01 whose 8-hour label ends by ``train_end_hour``."""
    X, target = ds["X"], ds["target"]
    rows = np.argwhere(training_mask(ds, train_end_hour))
    x = X[rows[:, 0], rows[:, 1]]
    y = target[rows[:, 0], rows[:, 1]]
    model = lgb.LGBMRegressor(**LGB_PARAMS)
    model.fit(x, y)
    return model


def predict_quarter(ds: dict, model: lgb.LGBMRegressor, start: int, end: int) -> np.ndarray:
    X = ds["X"]
    out = np.full((end - start, X.shape[1]), np.nan)
    ok = _valid_features(ds, start, end)
    rows = np.argwhere(ok)
    if len(rows):
        out[rows[:, 0], rows[:, 1]] = model.predict(X[start:end][rows[:, 0], rows[:, 1]])
    return out


def trade_slots(ds: dict, pred: np.ndarray, start: int, legs: int = 3) -> np.ndarray:
    """Trades at 00/08/16 UTC: rows [hour, symbol, side, gross, funding, cost, net, pred].

    ``pred`` covers hours ``start..start+len(pred)``. ``legs`` is the number of longs and
    the number of shorts in every slot.
    """
    out = []
    for local in range(len(pred)):
        h = start + local
        if h % 8 != 0:
            continue
        p = pred[local]
        allowed = ds["allowed"][h] & np.isfinite(p)
        idx = np.flatnonzero(allowed)
        if len(idx) < 2 * legs:
            continue
        order = idx[np.argsort(p[idx], kind="stable")]
        longs, shorts = order[-legs:], order[:legs]
        for sym_i, side in [(j, 1) for j in longs] + [(j, -1) for j in shorts]:
            entry = ds["entry"][h, sym_i]
            if not np.isfinite(entry) or entry <= 0:
                continue
            exit_raw = ds["exit_raw"][h, sym_i]
            if np.isfinite(exit_raw) and exit_raw > 0:
                exit_px = exit_raw
                forced = False
            else:
                lc = ds["last_close"][h, sym_i]
                if not np.isfinite(lc) or lc <= 0:
                    continue
                exit_px = lc * (1 - side * 0.01)
                forced = True
            gross = side * (exit_px / entry - 1)
            fund = -side * ds["funding"][h, sym_i]
            cost = float(ds["cost"][h, sym_i])
            out.append(
                (h, sym_i, side, gross, fund, cost, gross + fund - 2 * cost, p[sym_i], forced)
            )
    return np.array(out, dtype=[("hour", "i4"), ("sym", "i4"), ("side", "i1"), ("gross", "f8"),
                                ("funding", "f8"), ("cost", "f8"), ("net", "f8"), ("pred", "f8"),
                                ("forced", "?")])


def rank_corr(pred: np.ndarray, actual: np.ndarray) -> float:
    """Spearman correlation of finite prediction/actual pairs."""
    ok = np.isfinite(pred) & np.isfinite(actual)
    if ok.sum() < 3:
        return float("nan")
    a = np.argsort(np.argsort(pred[ok]))
    b = np.argsort(np.argsort(actual[ok]))
    return float(np.corrcoef(a, b)[0, 1])


def evaluate(ds: dict, trades: np.ndarray, control: np.ndarray | None = None,
             label: str = "") -> dict:
    """Compute the protocol metrics (and the pass mark when a random control is given)."""
    net = trades["net"]
    gross = trades["gross"]
    if len(trades) == 0:
        return {"label": label, "trades": 0, "passed": False}
    mean = float(net.mean())
    mean_gross = float(gross.mean())
    # week id: 2022-01-01 was a Saturday; Monday 2021-12-27 00:00 is hour -120
    raw_week = (trades["hour"].astype(np.int64) + 24 * 5) // (7 * 24)
    weeks, week = np.unique(raw_week, return_inverse=True)
    n_week = len(weeks)
    total = np.bincount(week, weights=net, minlength=n_week)
    count = np.bincount(week, minlength=n_week)
    rng = np.random.default_rng(SEED)
    draws = rng.integers(0, n_week, (10_000, n_week))
    means = total[draws].sum(1) / np.maximum(count[draws].sum(1), 1)
    lo, hi = np.percentile(means, [2.5, 97.5])
    y2022 = net[trades["hour"] < 365 * 24]
    y2023 = net[trades["hour"] >= 365 * 24]
    ordered = np.sort(net)
    k = max(1, int(np.floor(len(ordered) * 0.01)))
    trimmed = ordered[k:-k] if len(ordered) > 2 * k else np.array([])
    stress_net = gross + trades["funding"] - 2 * STRESS
    st_total = np.bincount(week, weights=stress_net, minlength=n_week)
    st_mean = st_total[draws].sum(1) / np.maximum(count[draws].sum(1), 1)
    st_lo, st_hi = np.percentile(st_mean, [2.5, 97.5])
    slot_net = []
    for h in np.unique(trades["hour"]):
        slot_net.append(net[trades["hour"] == h].mean())
    eq = np.cumprod(1 + np.array(slot_net))
    dd = float((eq / np.maximum.accumulate(np.r_[1.0, eq])[1:] - 1).min())
    res = {
        "label": label,
        "trades": int(len(net)),
        "weeks": int(len(weeks)),
        "mean_gross_bps": mean_gross * 1e4,
        "mean_net_bps": mean * 1e4,
        "ci_lo_bps": float(lo) * 1e4,
        "ci_hi_bps": float(hi) * 1e4,
        "net_2022h2_bps": float(y2022.mean() * 1e4),
        "net_2023_bps": float(y2023.mean() * 1e4),
        "trimmed_bps": float(trimmed.mean() * 1e4) if len(trimmed) else float("nan"),
        "stress_lo_bps": float(st_lo) * 1e4,
        "stress_hi_bps": float(st_hi) * 1e4,
        "funding_bps": float(trades["funding"].mean() * 1e4),
        "forced": int(trades["forced"].sum()),
        "worst_dd": dd,
    }
    if control is not None and len(control):
        res["control_mean_bps"] = float(control.mean() * 1e4)
        res["control_97_5_bps"] = float(np.percentile(control, 97.5) * 1e4)
        res["beats_control"] = bool(mean > np.percentile(control, 97.5))
    res["pass_trades"] = len(net) >= PASS_TRADES and len(weeks) >= 60
    res["pass_ci"] = bool(lo > 0)
    res["pass_halves"] = bool(y2022.mean() > 0 and y2023.mean() > 0)
    res["pass_trimmed"] = bool(len(trimmed) and trimmed.mean() > 0)
    res["pass_stress"] = bool(st_lo > 0)
    res["pass_dd"] = bool(dd > -0.40)
    res["pass_control"] = bool(res.get("beats_control", False))
    res["passed"] = all(
        res[k]
        for k in (
            "pass_trades", "pass_ci", "pass_halves", "pass_trimmed",
            "pass_stress", "pass_dd", "pass_control",
        )
    )
    return res


def walk_forward(ds: dict, verbose: bool = True) -> dict:
    """Run the six quarterly out-of-sample folds; return predictions, trades and diagnostics."""
    pred = np.full((H_COUNT, len(ds["symbols"])), np.nan)
    quarters = []
    for year, month in FOLDS[:-1]:
        start, end = quarter_bounds(year, month)
        model = fit_model(ds, start)
        p = predict_quarter(ds, model, start, end)
        pred[start:end] = p
        ok = _valid_features(ds, start, end) & np.isfinite(ds["target"][start:end])
        actual = ds["target"][start:end][ok]
        pp = p[ok]
        rc = rank_corr(pp, actual)
        # slot rows (multiples of 8 hours since 2022-01-01)
        hh = np.arange(start, end)
        slots = hh % 8 == 0
        quarters.append({
            "quarter": f"{year}-{month:02d}",
            "rows": int(ok.sum()),
            "rank_corr": rc,
            "slots": int(slots.sum()),
        })
        if verbose:
            print(f"{year}-{month:02d}: rows={int(ok.sum())} rank_corr={rc:+.3f} "
                  f"slots={int(slots.sum())}", flush=True)
    h_start = quarter_bounds(2022, 7)[0]
    trades = trade_slots(ds, pred[h_start:], h_start)
    # rank correlation by half and overall on the OOS rows
    start = h_start
    ok_all = _valid_features(ds, start, H_COUNT) & np.isfinite(ds["target"][start:])
    rc_all = rank_corr(pred[start:][ok_all], ds["target"][start:][ok_all])
    half1 = np.arange(start, H_COUNT) < 365 * 24
    ok1 = ok_all & half1[:, None]
    ok2 = ok_all & ~half1[:, None]
    rc_h2 = rank_corr(pred[start:][ok1], ds["target"][start:][ok1])
    rc_2023 = rank_corr(pred[start:][ok2], ds["target"][start:][ok2])
    # pooled prediction deciles vs mean realized relative return (in bps)
    all_pred = pred[start:][ok_all]
    all_act = ds["target"][start:][ok_all]
    qs = np.quantile(all_pred, np.linspace(0, 1, 11))
    deciles = []
    for i in range(10):
        m = (all_pred >= qs[i]) & (all_pred <= qs[i + 1] if i == 9 else all_pred < qs[i + 1])
        deciles.append(float(all_act[m].mean() * 1e4) if m.any() else float("nan"))
    return {"pred": pred, "trades": trades, "quarters": quarters,
            "rank_corr_all": rc_all, "rank_corr_2022h2": rc_h2, "rank_corr_2023": rc_2023,
            "deciles_bps": deciles}


def random_control(ds: dict, trades: np.ndarray, draws: int = 1000,
                   legs: int | None = None) -> np.ndarray:
    """Mean net per trade of random long/short portfolios on the same trade hours."""
    if legs is None:
        legs = 3
    rng = np.random.default_rng(SEED + 1)
    hours = np.unique(trades["hour"])
    tot = np.zeros(draws)
    cnt = np.zeros(draws)
    for h in hours:
        idx = np.flatnonzero(ds["allowed"][h])
        entry = ds["entry"][h, idx]
        exit_raw = ds["exit_raw"][h, idx]
        last = ds["last_close"][h, idx]
        ok = np.isfinite(entry) & (np.isfinite(exit_raw) | np.isfinite(last))
        if ok.sum() < 2 * legs:
            continue
        idx, entry, exit_raw, last = idx[ok], entry[ok], exit_raw[ok], last[ok]
        m = len(idx)
        exit_px = np.where(np.isfinite(exit_raw), exit_raw, last)
        gross_long = exit_px / entry - 1
        # for a coin with missing exit, apply the 1% penalty on the relevant side
        missing = ~np.isfinite(exit_raw)
        gross_long = np.where(missing, last * 0.99 / entry - 1, gross_long)
        gross_short = -np.where(missing, last * 1.01 / entry - 1, exit_raw / entry - 1)
        fund = ds["funding"][h, idx]
        cost = ds["cost"][h, idx]
        long_net = gross_long - fund - 2 * cost
        short_net = gross_short + fund - 2 * cost
        score = rng.random((draws, m))
        pick = np.argpartition(score, 2 * legs - 1, axis=1)[:, : 2 * legs]
        order = np.argsort(score[np.arange(draws)[:, None], pick], axis=1)
        pick = pick[np.arange(draws)[:, None], order]
        tot += long_net[pick[:, :legs]].sum(1) + short_net[pick[:, legs:]].sum(1)
        cnt += 2 * legs
    return tot / np.maximum(cnt, 1)


def main(argv: list[str]) -> None:
    mode = argv[1] if len(argv) > 1 else "run"
    if mode == "build":
        symbols, _, _, _ = universe_plan()
        todo = [s for s in symbols if not (CACHE / "symbols" / f"{s}.npz").exists()]
        print(f"building {len(todo)} of {len(symbols)} symbols", flush=True)
        with ProcessPoolExecutor(max_workers=6) as pool:
            for i, s in enumerate(pool.map(cache_symbol, todo), 1):
                print(f"{i}/{len(todo)} {s}", flush=True)
        return
    ds = dataset()
    result = walk_forward(ds)
    control = random_control(ds, result["trades"])
    res = evaluate(ds, result["trades"], control)
    for k, v in res.items():
        print(f"{k}: {v}")
    print("quarters:", result["quarters"])
    print("rank corr all/2022h2/2023:", result["rank_corr_all"], result["rank_corr_2022h2"],
          result["rank_corr_2023"])
    print("deciles bps low->high:", [round(x, 1) for x in result["deciles_bps"]])
    np.savez(CACHE / "result.npz", pred=result["pred"])
    np.save(CACHE / "trades.npy", result["trades"])


if __name__ == "__main__":
    np.seterr(invalid="ignore", divide="ignore")
    main(sys.argv)
