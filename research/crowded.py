"""Crowded side unwinds on 30 futures, 2022-2023. Rules: .docs/research/robots-protocol.md.

Usage: uv run python crowded.py <1d and funding folder> <5m and metrics folder> <BTC 5m folder>
"""

import csv
import io
import sys
import zipfile
from datetime import UTC, date, datetime
from pathlib import Path

import numpy as np

import ranking
import robots as r

DAY = 288
FIRST = date(2021, 12, 1)
DAYS = (date(2024, 1, 1) - FIRST).days
N = DAYS * DAY
START = int(datetime(2021, 12, 1, tzinfo=UTC).timestamp())
STRESS = 0.0015


def rows(path):
    with zipfile.ZipFile(path) as z, z.open(z.namelist()[0]) as f:
        yield from csv.reader(io.TextIOWrapper(f))


def bars(folder, symbol):
    open_, close = np.full(N, np.nan), np.full(N, np.nan)
    for path in Path(folder).glob(f"{symbol}-5m-*.zip"):
        for row in rows(path):
            if row[0].isdigit():
                i = (int(row[0]) // 1000 - START) // 300
                if 0 <= i < N:
                    open_[i], close[i] = float(row[1]), float(row[4])
    return open_, close


def open_interest(folder, symbol):
    out = np.full(N, np.nan)
    for path in Path(folder).glob(f"{symbol}-metrics-*.zip"):
        for row in rows(path):
            if row[0][:1].isdigit() and row[2]:
                stamp = datetime.fromisoformat(row[0]).replace(tzinfo=UTC).timestamp()
                i = (int(stamp) - START) // 300
                if 0 <= i < N and float(row[2]) > 0:
                    out[i] = float(row[2])
    return out


def funding(folder, symbol):
    paid = np.zeros(N)
    last = np.full(N, np.nan)
    for path in Path(folder).glob(f"{symbol}-fundingRate-*.zip"):
        for row in rows(path):
            if row[0].isdigit():
                i = (int(row[0]) // 1000 - START) // 300
                if 0 <= i < N:
                    paid[i] += float(row[2])
                    last[i] = float(row[2])
    return paid, carry(last, 8 * 12 + 1)


def carry(x, limit):
    """Last known value, at most `limit` bars old."""
    at = np.maximum.accumulate(np.where(np.isfinite(x), np.arange(len(x)), -1))
    out = np.where(at >= 0, x[at], np.nan)
    out[np.arange(len(x)) - at > limit] = np.nan
    return out


def past_percentile(x, p, days=60):
    table, out = x.reshape(-1, DAY), np.full(len(x), np.nan)
    for d in range(days, len(table)):
        window = table[d - days : d]
        if np.isfinite(window).mean() > 0.8:
            out[d * DAY : (d + 1) * DAY] = np.nanpercentile(window, p)
    return out


def signal(oi, rate):
    """+1 long, -1 short, known at the close of each bar."""
    late = np.r_[np.nan, carry(oi, 12)[:-1]]
    growth = np.full(N, np.nan)
    growth[DAY:] = np.log(late[DAY:] / late[:-DAY])
    hot = growth > past_percentile(growth, 80)
    short = hot & (rate > past_percentile(rate, 90))
    long = hot & (rate < past_percentile(rate, 10))
    return np.where(short, -1, np.where(long, 1, 0))


def trades(sig, open_, close, paid, allowed, hold, last_hour, btc):
    """Entry two bars after the bar of the signal. Rows: entry, side, gross, funding, BTC hedge."""
    out, free, known = [], 0, carry(close, N)
    for i in np.flatnonzero(sig) + 2:
        if i < free or i + hold >= N or not np.isfinite(open_[i]) or not allowed[i // DAY]:
            continue
        if (i % DAY) >= last_hour * 12:
            continue
        side, end = sig[i - 2], open_[i + hold]
        if not np.isfinite(end):
            end = known[i + hold - 1] * (1 - side * 0.01)
        fund = -side * paid[i + 1 : i + hold + 1].sum()
        hedge = -side * (btc[i + hold] / btc[i] - 1)
        out.append((i, side, side * (end / open_[i] - 1), fund, hedge))
        free = i + hold
    return out


def show(name, table, cost, tail=1.25):
    t, side, gross, fund, hedge, base = table.T
    net = gross + fund - (2 * base if cost is None else 2 * cost)
    week = (t // (7 * DAY)).astype(int)
    week -= week.min()
    total, count = np.bincount(week, net), np.bincount(week)
    pick = np.random.default_rng(7).integers(0, len(total), (10000, len(total)))
    means = total[pick].sum(1) / np.maximum(count[pick].sum(1), 1) * 1e4
    low, high = np.percentile(means, [tail, 100 - tail])
    new_year = (date(2023, 1, 1) - FIRST).days * DAY
    cut = max(1, len(net) // 100)
    middle = np.sort(net)[cut:-cut].mean() * 1e4
    print(
        f"{name:24} trades {len(net):5} long {np.mean(side > 0):.0%} "
        f"gross {gross.mean() * 1e4:+6.1f} "
        f"funding {fund.mean() * 1e4:+5.1f} net {net.mean() * 1e4:+6.1f} "
        f"bps [{low:+.1f}, {high:+.1f}] "
        f"2022 {net[t < new_year].mean() * 1e4:+.1f} 2023 {net[t >= new_year].mean() * 1e4:+.1f} "
        f"without best and worst 1% {middle:+.1f} "
        f"| with BTC hedge {(net + hedge).mean() * 1e4 - 12:+.1f}"
    )


def main():
    daily_folder, folder, btc_folder = sys.argv[1:4]
    seg = r.load(daily_folder)[0]
    allowed = r.universe(seg, sorted(ranking.INDEXES | set(r.ORIGINAL)))
    offset = seg["days"].index(FIRST)
    btc = carry(bars(btc_folder, "BTCUSDT")[0], N)
    volume = np.where(allowed, np.nan_to_num(seg["quote"]), -1)
    liquid = np.argsort(np.argsort(-volume, axis=1), axis=1) < 15
    looks = {"day trade, 8 h": (96, 16), "24 h": (288, 24)}
    tables = {k: [] for k in looks}
    for symbol in sorted(set(np.array(seg["symbols"])[allowed[offset + 31 :].any(0)])):
        columns = [j for j, s in enumerate(seg["symbols"]) if s == symbol]
        mine = allowed[offset:, columns].any(1)
        mine[:31] = False  # 2022 onward
        cheap = liquid[offset:, columns].any(1)
        open_, close = bars(folder, symbol)
        paid, rate = funding(daily_folder, symbol)
        sig = signal(open_interest(folder, symbol), rate)
        for name, (hold, hour) in looks.items():
            for row in trades(sig, open_, close, paid, mine, hold, hour, btc):
                base = 0.0008 if cheap[row[0] // DAY - 1] else 0.0011
                tables[name].append((*row, base))
    for name, rows_ in tables.items():
        table = np.array(rows_)
        show(name, table, None)
        show(name + ", stress", table, STRESS)


if __name__ == "__main__":
    np.seterr(invalid="ignore", divide="ignore")
    main()
