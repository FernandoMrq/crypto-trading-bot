"""Ranking 30 futures against each other: two rules voted before this data was opened.

- day: at 00:00 UTC buy the 6 weakest coins of the last 24 h, short the 6 strongest, hold 24 h.
- week: on Mondays buy the 6 strongest of the last 21 days, short the 6 weakest, hold 7 days.
Universe: 30 USDT perpetuals by the previous month's median volume, 90 days old, dead ones included.
Cost per side: 8 bps for volume ranks 1 to 15, 11 bps for 16 to 30, plus real funding.
Pass on 2022-2023: lower bound of 97.5% intervals (two looks) above zero, both years positive.

Usage: uv run python ranking.py <folder with 1d candles and fundingRate zips>
"""

import csv
import io
import sys
import zipfile
from datetime import date
from pathlib import Path

import numpy as np

import robots as r

INDEXES = {"BTCDOMUSDT", "DEFIUSDT", "FOOTBALLUSDT", "BLUEBIRDUSDT"}


def funding(folder, seg):
    """Rate paid by a long from the open of each day to the next open, exit stamp included."""
    out = np.zeros(seg["open"].shape)
    first = (seg["days"][0] - date(1970, 1, 1)).days
    where = {}
    for j, s in enumerate(seg["symbols"]):
        where.setdefault(s, []).append(j)
    for path in Path(folder).glob("*-fundingRate-*.zip"):
        columns = where.get(path.name.split("-fundingRate-")[0])
        if not columns:
            continue
        with zipfile.ZipFile(path) as z, z.open(z.namelist()[0]) as f:
            for row in csv.reader(io.TextIOWrapper(f)):
                if row[0].isdigit():
                    day = (int(row[0]) - 3_600_000) // 86_400_000 - first
                    if 0 <= day < len(out):
                        out[day, columns] += float(row[2])
    return out


def baskets(seg, paid, days, side, only_monday, picks=6):
    """side +1 buys the strongest, -1 the weakest. Rows: entry day, gross, net per unit traded."""
    allowed, past = r.universe(seg), r.change(seg["close"], 1 if days == 1 else 21)
    o, c, rows = seg["open"], seg["close"], []
    for t in range(len(o) - days - 1):
        entry = t + 1
        if only_monday and seg["days"][entry].weekday() != 0:
            continue
        ok = allowed[entry] & np.isfinite(past[t]) & np.isfinite(o[entry])
        if ok.sum() < 24:
            continue
        order = np.flatnonzero(ok)[np.argsort(past[t, ok], kind="stable")]
        weak, strong = order[:picks], order[-picks:]
        liquid = np.argsort(np.argsort(-np.where(ok, np.nan_to_num(seg["quote"][t]), -1))) < 15
        gross = net = 0.0
        for coins, sign in ((strong, side), (weak, -side)):
            for j in coins:
                span = slice(entry, entry + days)
                alive = np.isfinite(o[entry : entry + days + 1, j])
                if alive.all():
                    price = o[entry + days, j]
                else:  # stopped trading: out at the last close minus 1%
                    price = c[entry + np.argmin(alive) - 1, j] * (1 - sign * 0.01)
                g = sign * (price / o[entry, j] - 1)
                gross += g / (2 * picks)
                cost = 2 * (0.0008 if liquid[j] else 0.0011)
                net += (g - sign * np.nansum(paid[span, j]) - cost) / (2 * picks)
        rows.append((entry, gross, net))
    return np.array(rows)


def show(name, seg, rows, a, b, block):
    k = np.array([a <= seg["days"][int(t)] <= b for t in rows[:, 0]])
    gross, net = rows[k, 1] * 1e4, rows[k, 2] * 1e4
    rng = np.random.default_rng(7)
    starts = rng.integers(0, len(net), (10000, max(1, len(net) // block)))
    wrapped = np.r_[0, np.cumsum(np.r_[net, net[:block]])]
    means = (wrapped[starts + block] - wrapped[starts]).sum(1) / (starts.shape[1] * block)
    low, high = np.percentile(means, [1.25, 98.75])
    trimmed = np.sort(net)[: -max(1, len(net) // 100)].mean()
    print(
        f"{name:5} {a.year}-{b.year} baskets {len(net):4} gross {gross.mean():+6.1f} "
        f"net {net.mean():+6.1f} bps [{low:+.1f}, {high:+.1f}] without best 1% {trimmed:+6.1f} "
        f"win {np.mean(net > 0):.0%}"
    )


if __name__ == "__main__":
    np.seterr(invalid="ignore", divide="ignore")
    seg = r.load(sys.argv[1])[0]
    keep = [j for j, s in enumerate(seg["symbols"]) if s not in INDEXES]
    seg = {k: v[:, keep] if isinstance(v, np.ndarray) else v for k, v in seg.items()}
    seg["symbols"] = [seg["symbols"][j] for j in keep]
    paid = funding(sys.argv[1], seg)
    for name, days, side, monday, block in (("day", 1, -1, False, 7), ("week", 7, 1, True, 4)):
        rows = baskets(seg, paid, days, side, monday)
        for a, b in ((2022, 2023), (2022, 2022), (2023, 2023), (2020, 2021)):
            show(name, seg, rows, date(a, 1, 1), date(b, 12, 31), block)
