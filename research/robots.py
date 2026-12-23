"""Slow-trend and all-strategies robots on daily candles. Rules: .docs/research/robots-protocol.md.

Usage: uv run python robots.py <folder with SYMBOL-1d-YYYY-MM.zip> [--final]
Without --final, period C (2025-09 to 2026-10) is neither traded nor printed for robot 2.
"""

import csv
import io
import re
import sys
import zipfile
from datetime import date, timedelta
from pathlib import Path

import lightgbm as lgb
import numpy as np

COST = 0.0016
SEALED = (date(2024, 1, 1), date(2025, 5, 31))
ORIGINAL = ("BTCUSDT", "ETHUSDT", "SOLUSDT", "XRPUSDT")
NOT_COINS = set(
    "USDC TUSD PAX USDP BUSD DAI SUSD FDUSD AEUR EUR EURI GBP AUD UST USTC USDS USDSB USD1 "
    "XUSD BFUSD USDE PYUSD RLUSD U WBTC WBETH BNSOL BTCB PAXG XAUT".split()
)
PERIODS = {
    "A 2018-2021": (date(2018, 1, 1), date(2021, 12, 31)),
    "A 2019-2021": (
        date(2019, 1, 9),
        date(2021, 12, 31),
    ),  # the learner's first predictions are of 2019-01
    "B 2022-2023": (date(2022, 1, 1), date(2023, 12, 31)),
    "C 2025-09 to 2026-10": (date(2025, 9, 1), date(2026, 10, 31)),
}
RULE = [p for p in PERIODS if p != "A 2019-2021"]
LEARNER = [p for p in PERIODS if p != "A 2018-2021"]
FIELDS = ("open", "high", "low", "close", "quote")


def is_coin(symbol):
    if symbol[:-4] in NOT_COINS:
        return False
    return not re.search(r"(UP|DOWN|BULL|BEAR)USDT$", symbol) or symbol in ("JUPUSDT", "SYRUPUSDT")


def split_renamed(series):
    """Splits {day: row} where trading stopped and came back at a price over 3 times away."""
    parts, current, last = [], {}, None
    for day in sorted(series):
        if last and (day - last).days > 1:
            jump = series[day][0] / series[last][3]
            if not 1 / 3 < jump < 3:
                parts.append(current)
                current = {}
        current[day] = series[day]
        last = day
    return [*parts, current]


def read_symbol(paths):
    series = {}
    for path in paths:
        with zipfile.ZipFile(path) as z, z.open(z.namelist()[0]) as f:
            for row in csv.reader(io.TextIOWrapper(f)):
                if not row[0].isdigit():
                    continue
                stamp = int(row[0])
                seconds = stamp // (1_000_000 if stamp > 10**14 else 1000)
                day = date(1970, 1, 1) + timedelta(seconds // 86400)
                if SEALED[0] <= day <= SEALED[1]:
                    raise SystemExit(f"{path}: sealed day {day}")
                values = [float(row[i]) for i in (1, 2, 3, 4, 7)]
                if min(values[:4]) > 0:
                    series[day] = values
    return series


def load(folder):
    """Two independent segments, before and after the sealed period."""
    files = {}
    for path in sorted(Path(folder).glob("*-1d-*.zip")):
        files.setdefault(path.name.split("-1d-")[0], []).append(path)
    columns = []
    for symbol, paths in files.items():
        if is_coin(symbol):
            series = read_symbol(paths)
            for after in (False, True):
                half = {d: v for d, v in series.items() if (d > SEALED[1]) == after}
                columns += [(symbol, after, part) for part in split_renamed(half) if part]
    segments = []
    for after, start, end in (
        (False, date(2017, 8, 17), date(2023, 12, 31)),
        (True, date(2025, 6, 1), date(2026, 10, 31)),
    ):
        chosen = [c for c in columns if c[1] == after]
        days = [start + timedelta(i) for i in range((end - start).days + 1)]
        data = np.full((len(FIELDS), len(days), len(chosen)), np.nan)
        for j, (_, _, part) in enumerate(chosen):
            for day, row in part.items():
                if start <= day <= end:
                    data[:, (day - start).days, j] = row
        segments.append(
            {
                "days": days,
                "symbols": [c[0] for c in chosen],
                **dict(zip(FIELDS, data, strict=True)),
            }
        )
    return segments


def rolling(x, window, f):
    out = np.full(x.shape, np.nan)
    if len(x) >= window:
        view = np.lib.stride_tricks.sliding_window_view(x, window, axis=0)
        out[window - 1 :] = f(view, axis=-1)
    return out


def change(x, days):
    out = np.full(x.shape, np.nan)
    out[days:] = x[days:] / x[:-days] - 1
    return out


def universe(seg, exclude=(), size=30, age=90):
    """For each day, the coins allowed that month, by the previous month's median volume."""
    days, quote = seg["days"], seg["quote"]
    allowed = np.zeros(quote.shape, bool)
    banned = np.isin(seg["symbols"], exclude)
    firsts = [i for i, d in enumerate(days) if d.day == 1 and i > 0]
    for k, i in enumerate(firsts):
        previous = [j for j in range(max(0, i - 31), i) if days[j].month == days[i - 1].month]
        median = np.nanmedian(np.where(np.isfinite(quote[previous]), quote[previous], 0), axis=0)
        old = np.isfinite(quote[:i]).sum(0) >= age
        trading = np.isfinite(quote[i - 1])
        median[~old | ~trading | banned] = -1
        top = np.argsort(-median, kind="stable")[:size]
        end = firsts[k + 1] if k + 1 < len(firsts) else len(days)
        allowed[i:end, top[median[top] > 0]] = True
    return allowed


def simulate(seg, target):
    """target[t]: weights decided at the close of day t, traded at the open of t + 1.

    Returns, for day t + 1 onward, net return, invested share and traded share per day.
    """
    o, c = seg["open"], seg["close"]
    n, m = o.shape
    net, invested, traded = np.zeros(n), np.zeros(n), np.zeros(n)
    held = np.zeros(m)  # value of each coin at the open, as a share of the wallet
    for t in range(n - 2):
        want = np.where(np.isfinite(o[t + 1]), target[t], 0)
        turnover = np.abs(want - held).sum()
        gone = ~np.isfinite(o[t + 2])
        price = np.where(gone, c[t + 1] * 0.99, o[t + 2])
        r = np.where(want > 0, np.nan_to_num(price / o[t + 1] - 1), 0)
        growth = 1 + (want * r).sum() - turnover * COST
        net[t + 1], invested[t + 1], traded[t + 1] = growth - 1, want.sum(), turnover
        held = np.where(gone, 0, want * (1 + r)) / growth
    return net, invested, traded


def hold_return(seg, allowed):
    o, c = seg["open"], seg["close"]
    out = np.zeros(len(o))
    for t in range(len(o) - 2):
        k = allowed[t + 1] & np.isfinite(o[t + 1])
        if k.any():
            price = np.where(np.isfinite(o[t + 2, k]), o[t + 2, k], c[t + 1, k] * 0.99)
            out[t + 1] = np.mean(price / o[t + 1, k] - 1)
    return out


def block_interval(x, block=28, draws=5000, seed=7, tail=2.5):
    """Interval of the yearly sum of a daily series, resampling circular blocks."""
    rng = np.random.default_rng(seed)
    wrapped = np.r_[0, np.cumsum(np.r_[x, x[:block]])]
    starts = rng.integers(0, len(x), (draws, max(1, len(x) // block)))
    means = (wrapped[starts + block] - wrapped[starts]).sum(1) / (starts.shape[1] * block)
    low, high = np.percentile(means, [tail, 100 - tail]) * 365.25
    return x.mean() * 365.25, low, high


def in_period(seg, period):
    a, b = PERIODS[period]
    return np.array([a <= d <= b for d in seg["days"]]) & (
        np.arange(len(seg["days"])) < len(seg["days"]) - 2
    )


def summary(wealth):
    yearly = wealth[-1] ** (365.25 / len(wealth)) - 1
    fall = (wealth / np.maximum.accumulate(np.r_[1, wealth])[1:] - 1).min()
    return f"year {yearly:+7.1%} fall {fall:5.0%}"


def report(name, runs, periods, tail=2.5):
    """runs: (segment, (net, invested, traded), universe return) per segment."""
    everything = {}
    for period in periods:
        for seg, (net, invested, traded), hold in runs:
            k = in_period(seg, period)
            if k.sum() < 60:
                continue
            x, h, share = net[k], hold[k], invested[k].mean()
            timing = x - share * h
            everything[period] = timing
            wealth, passive = np.cumprod(1 + x), np.cumprod(1 + share * h)
            mean, low, high = block_interval(timing)
            print(
                f"{name:22} {period:21} {summary(wealth)} | same share held {summary(passive)} "
                f"| invested {share:4.0%} traded/day {traded[k].mean():5.1%} "
                f"| timing {mean:+6.1%} [{low:+.1%}, {high:+.1%}]"
            )
    for label, chosen in (
        ("all together", list(everything)),
        ("since 2022", [p for p in everything if p[0] != "A"]),
    ):
        if len(chosen) > 1:
            mean, low, high = block_interval(
                np.concatenate([everything[p] for p in chosen]), tail=tail
            )
            print(f"{name:22} {label:21} timing {mean:+6.1%} [{low:+.1%}, {high:+.1%}]")
    return everything


def trend_target(seg, allowed):
    votes = sum(
        (np.nan_to_num(change(seg["close"], d), nan=-1) > 0).astype(float) for d in (14, 28, 56)
    )
    tradable = np.vstack(
        [allowed[1:], allowed[-1:]]
    )  # decided at the close, for the next day's list
    return np.where(tradable, votes / 3 / 30, 0)


def rank_within(x, allowed):
    y = np.where(allowed & np.isfinite(x), x, np.nan)
    order = np.argsort(np.argsort(np.where(np.isfinite(y), y, np.inf), axis=1), axis=1).astype(
        float
    )
    count = np.isfinite(y).sum(1, keepdims=True)
    return np.where(np.isfinite(y), order / np.maximum(count - 1, 1) - 0.5, np.nan)


def features(seg, allowed, extra=False):
    c, h, low, q = seg["close"], seg["high"], seg["low"], seg["quote"]
    daily = change(c, 1)
    returns = {d: change(c, d) for d in (1, 3, 7, 14, 28, 56)}
    vol7, vol30 = rolling(daily, 7, np.std), rolling(daily, 30, np.std)
    up, down = np.maximum(daily, 0), np.maximum(-daily, 0)
    gain, loss = rolling(up, 14, np.mean), rolling(down, 14, np.mean)
    mean20, sd20 = rolling(c, 20, np.mean), rolling(c, 20, np.std)
    with np.errstate(divide="ignore", invalid="ignore"):
        columns = {f"ret{d}": r / (vol30 * np.sqrt(d)) for d, r in returns.items()}
        columns |= {
            "above50": c / rolling(c, 50, np.mean) - 1,
            "above200": c / rolling(c, 200, np.mean) - 1,
            "high20": c / rolling(h, 20, np.max) - 1,
            "low10": c / rolling(low, 10, np.min) - 1,
            "rsi14": gain / (gain + loss),
            "bollinger": (c - mean20) / sd20,
            "volume": np.log(q / rolling(q, 20, np.mean)),
            "vol7": vol7,
            "vol30": vol30,
        }
        columns |= {f"rank{d}": rank_within(r, allowed) for d, r in returns.items()}
        btc = [j for j, s in enumerate(seg["symbols"]) if s == "BTCUSDT"][0]
        shape = np.ones(c.shape)
        for d in (7, 28):
            columns[f"btc{d}"] = returns[d][:, [btc]] * shape
        rising = np.where(allowed & np.isfinite(returns[7]), returns[7] > 0, np.nan)
        columns["breadth"] = (
            np.nanmean(np.where(np.isfinite(rising), rising, np.nan), axis=1, keepdims=True) * shape
        )
        if extra:  # version 2: signals found in round 4, Opus
            seen = np.cumsum(np.isfinite(c), axis=0)
            market = np.nanmean(np.where(allowed, daily, np.nan), axis=1, keepdims=True)
            columns |= {
                "biggest28": rolling(daily, 28, np.max),
                "age": np.where(np.isfinite(c), np.log(np.maximum(seen, 1)), np.nan),
                "volume_trend": np.log(rolling(q, 7, np.mean) / rolling(q, 90, np.mean)),
                "close_position": rolling((c - low) / (h - low), 7, np.mean),
                "best_excess7": rolling(daily - market, 7, np.max),
                "worst_excess7": rolling(daily - market, 7, np.min),
            }
    x = np.stack(list(columns.values()), axis=-1)
    return np.where(np.isfinite(x), x, np.nan), list(columns), vol30


def carry_last(c):
    """Last known close of each coin at each day."""
    at = np.maximum.accumulate(np.where(np.isfinite(c), np.arange(len(c))[:, None], 0), axis=0)
    return np.take_along_axis(c, at, axis=0)


def next_week(seg):
    """Return from the next open to the open 7 days later; a coin that stops loses 1% more."""
    o, c = seg["open"], seg["close"]
    out = np.full(o.shape, np.nan)
    last = np.full(o.shape[1], np.nan)
    filled = np.empty(o.shape)
    for t in range(len(o)):  # price at each open, or the last close minus 1% once trading stopped
        filled[t] = np.where(np.isfinite(o[t]), o[t], last * 0.99)
        last = np.where(np.isfinite(c[t]), c[t], last)
    out[:-8] = filled[8:] / o[1:-7] - 1
    return out


class Ridge:
    def __init__(self, x, y):
        self.mean, self.sd = np.nanmean(x, 0), np.nanstd(x, 0) + 1e-12
        z = self.scale(x)
        self.bias = y.mean()
        self.w = np.linalg.solve(
            z.T @ z + 0.01 * len(z) * np.eye(z.shape[1]), z.T @ (y - self.bias)
        )

    def scale(self, x):
        return np.clip(np.nan_to_num((x - self.mean) / self.sd), -5, 5)

    def predict(self, x):
        return self.scale(x) @ self.w + self.bias


def trees(x, y):
    params = dict(
        objective="l2",
        num_leaves=15,
        learning_rate=0.03,
        min_child_samples=500,
        verbose=-1,
        num_threads=8,
        seed=7,
    )
    return lgb.train(params, lgb.Dataset(x, y), 200)


def walk_forward(segments, lists, fit, extra=False, first=date(2019, 1, 1)):
    """Predictions for every coin-day of the universe, each from a model that saw only the past."""
    rows = []
    for s, (seg, allowed) in enumerate(zip(segments, lists, strict=True)):
        x, _, vol = features(seg, allowed, extra)
        tradable = np.vstack([allowed[1:], allowed[-1:]])
        y = np.clip(next_week(seg) / (vol * np.sqrt(7)), -5, 5)
        t, j = np.nonzero(tradable & np.isfinite(vol) & (vol > 0) & np.isfinite(seg["close"]))
        stamp = np.array([d.toordinal() for d in seg["days"]])[t]
        rows.append((np.full(len(t), s), t, j, stamp, x[t, j], y[t, j]))
    s, t, j, stamp, x, y = (np.concatenate(c) for c in zip(*rows, strict=True))
    scores = [np.full(seg["close"].shape, np.nan) for seg in segments]
    model = None
    for year in range(first.year, 2027):
        for month in (1, 4, 7, 10):
            start = date(year, month, 1)
            stop = date(year + (month == 10), (month + 3 - 1) % 12 + 1, 1)
            now = (stamp >= start.toordinal()) & (stamp < stop.toordinal())
            if not now.any():
                continue
            past = (stamp < start.toordinal() - 8) & np.isfinite(y)
            model = fit(x[past], y[past])
            p = model.predict(x[now])
            for k in range(len(segments)):
                here = s[now] == k
                scores[k][t[now][here], j[now][here]] = p[here]
    good = np.isfinite(y)
    got = np.array([scores[a][b, c] for a, b, c in zip(s, t, j, strict=True)])
    return scores, (stamp, got, y, good), model


def learner_target(seg, score, vol, picks=6, slices=7, calm=0.04):
    n, m = score.shape
    day = np.zeros((n, m))
    for t in range(n):
        s = np.where(np.isfinite(score[t]) & (score[t] > 0), score[t], -np.inf)
        top = np.argsort(-s, kind="stable")[:picks]
        top = top[np.isfinite(s[top])]
        day[t, top] = np.minimum(1, calm / vol[t, top]) / picks / slices
    summed = np.cumsum(day, axis=0)
    summed[slices:] -= np.cumsum(day, axis=0)[:-slices]
    return np.maximum(summed, 0)


def careful(seg, allowed, score, vol, gate=False, limit=0.2, wallet=0.02, target=None):
    """Versions 3 and 4: skip coins that moved alone, cap the wallet's volatility, follow BTC."""
    daily = change(seg["close"], 1)
    market = np.nanmean(np.where(allowed, daily, np.nan), axis=1, keepdims=True)
    wild = rolling((np.abs(daily - market) > limit).astype(float), 7, np.max) > 0
    if target is None:
        target = learner_target(seg, np.where(wild, np.nan, score), vol)
    else:  # weights made without a model
        target = np.where(wild, 0, target)
    known = np.nan_to_num(daily)
    for t in range(29, len(target)):
        swing = (known[t - 29 : t + 1] @ target[t]).std()
        target[t] *= min(1, wallet / swing) if swing > 0 else 1
    if gate:
        btc = seg["close"][:, [seg["symbols"].index("BTCUSDT")]]
        target *= sum(np.nan_to_num(change(btc, d), nan=-1) > 0 for d in (14, 28, 56)) / 3
    return target


def rank_skill(details, a, b):
    """Mean daily rank correlation between prediction and result, and its weekly t value."""
    stamp, got, y, good = details
    values = []
    for d in range(a.toordinal(), b.toordinal() + 1, 7):  # one day a week: results do not overlap
        k = (stamp == d) & good & np.isfinite(got)
        if k.sum() >= 10:
            r = lambda v: np.argsort(np.argsort(v)).astype(float)  # noqa: E731
            values.append(np.corrcoef(r(got[k]), r(y[k]))[0, 1])
    v = np.array(values)
    return (
        (v.mean(), v.mean() / v.std() * np.sqrt(len(v)), len(v))
        if len(v) > 10
        else (np.nan, np.nan, len(v))
    )


def main():
    final = "--final" in sys.argv
    segments = load(sys.argv[1])
    for seg in segments:
        print(len(seg["symbols"]), "series", seg["days"][0], "to", seg["days"][-1])
    others = [universe(seg, ORIGINAL) for seg in segments]
    full = [universe(seg) for seg in segments]
    print("\nRobot 1, slow trend on 30 coins without the original four (one look)")
    report(
        "trend, 30 others",
        [
            (s, simulate(s, trend_target(s, u)), hold_return(s, u))
            for s, u in zip(segments, others, strict=True)
        ],
        RULE,
    )
    print("\nFor comparison, the same rule with the original four allowed")
    report(
        "trend, top 30",
        [
            (s, simulate(s, trend_target(s, u)), hold_return(s, u))
            for s, u in zip(segments, full, strict=True)
        ],
        RULE,
    )
    print("\nRobot 2, all strategies together, first prediction 2019-01")
    periods = LEARNER if final else LEARNER[:2]
    versions = (
        ("ridge", Ridge, False, None),
        ("trees", trees, False, None),
        ("ridge 2", Ridge, True, None),
        ("ridge 3", Ridge, True, False),
        ("ridge 4", Ridge, True, True),
        ("trees 2", trees, True, None),
    )
    trained = {}
    for name, fit, extra, gate in versions:
        used = 2 if final else 1
        if (fit, extra) not in trained:
            trained[fit, extra] = walk_forward(segments[:used], full[:used], fit, extra)
        scores, details, _ = trained[fit, extra]
        runs = []
        for seg, u, score in zip(segments[:used], full[:used], scores, strict=True):
            vol = features(seg, u)[2]
            if gate is None:
                target = learner_target(seg, score, vol)
            else:
                target = careful(seg, u, score, vol, gate)
            runs.append((seg, simulate(seg, target), hold_return(seg, u)))
        report(name, runs, periods, tail=1.25)
        for p in periods:
            ic, t, weeks = rank_skill(details, *PERIODS[p])
            print(f"{name:22} {p:21} rank skill {ic:+.3f} (t {t:+.1f}, {weeks} weeks)")


if __name__ == "__main__":
    np.seterr(invalid="ignore", divide="ignore")
    import warnings

    warnings.filterwarnings("ignore", category=RuntimeWarning)
    main()
