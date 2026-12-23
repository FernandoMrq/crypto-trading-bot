"""One confirmation of the three rules left after round 5. Rules: .docs/research/robots-protocol.md.

Usage: uv run python confirm.py <spot 1d folder> <futures 1d and funding folder> [--kept]
Without --kept it runs on 2019-2023, to compare with the published numbers.
"""

import sys
from datetime import date

import numpy as np

import ranking
import robots as r

TAIL = 1.25


def brakes(seg, allowed):
    """The whole list without a model, brakes of version 4."""
    vol = r.features(seg, allowed)[2]
    tradable = np.vstack([allowed[1:], allowed[-1:]]) & np.isfinite(vol)
    share = np.where(tradable, np.minimum(1, 0.04 / vol) / 30, 0)
    return r.careful(seg, allowed, None, vol, gate=True, target=share)


def btc_trend(seg):
    j = seg["symbols"].index("BTCUSDT")
    btc = seg["close"][:, [j]]
    swing = r.rolling(r.change(btc, 1), 30, np.std)
    target = np.zeros(seg["close"].shape)
    votes = sum(np.nan_to_num(r.change(btc, d), nan=-1) > 0 for d in (14, 28, 56)) / 3
    target[:, [j]] = votes * np.nan_to_num(np.minimum(1, 0.02 / swing))
    alone = np.zeros(target.shape, bool)
    alone[:, j] = True
    return target, r.hold_return(seg, alone)


def moving_mean(x, window):
    """Mean of the known values, when at least 70% of the window is known."""
    good = np.isfinite(x)
    total = np.cumsum(np.vstack([np.zeros((1, x.shape[1])), np.where(good, x, 0)]), axis=0)
    count = np.cumsum(np.vstack([np.zeros((1, x.shape[1])), good]), axis=0)
    out = np.full(x.shape, np.nan)
    n = count[window:] - count[:-window]
    out[window - 1 :] = np.where(n >= window * 0.7, (total[window:] - total[:-window]) / n, np.nan)
    return out


def carry(seg, paid, cost=0.0008, hold=7):
    """Daily price, funding and cost parts of the funding rank, as a share of the wallet."""
    o, c = seg["open"], seg["close"]
    alive = np.isfinite(c)
    daily = r.change(c, 1)
    seen = np.arange(len(c))[:, None] - np.where(alive.any(0), alive.argmax(0), len(c))
    liquid = alive & (moving_mean(seg["quote"], 7) > 5e6)
    market = np.nanmean(np.where(liquid, daily, np.nan), axis=1, keepdims=True)
    market = np.where(np.isfinite(daily), market, np.nan)
    mean = moving_mean(market, 60)
    beta = (moving_mean(daily * market, 60) - moving_mean(daily, 60) * mean) / (
        moving_mean(market * market, 60) - mean**2
    )
    vol = moving_mean(daily**2, 30)
    rate = moving_mean(np.where(alive, paid, np.nan), 7)  # known: every stamp up to the next open
    ok = liquid & (seen >= 60) & np.isfinite(rate) & np.isfinite(beta) & np.isfinite(vol)
    slices = np.zeros(o.shape)
    for t in range(len(o) - 2):
        coins = np.flatnonzero(ok[t])
        if len(coins) < 25:
            continue
        order = coins[np.argsort(rate[t, coins], kind="stable")]
        q = max(3, int(len(order) * 0.2))
        low, high = order[:q], order[-q:]
        short = beta[t, low].mean() / max(beta[t, high].mean(), 0.2)
        slices[t, low] = 2 / (1 + short) / q
        slices[t, high] = -2 * short / (1 + short) / q
    parts, held = np.zeros((3, len(o))), np.zeros(o.shape[1])
    last = r.carry_last(c)
    for d in range(1, len(o) - 1):  # held from the open of day d to the next open
        want = slices[max(0, d - hold) : d].sum(0) / hold
        buy = np.where(np.isfinite(o[d]), o[d], last[d - 1])
        gone = ~np.isfinite(o[d + 1])
        sell = np.where(gone, last[d] * (1 - np.sign(want) * 0.01), o[d + 1])
        want = np.where(alive[d], want, 0)
        move = np.where(want != 0, np.nan_to_num(sell / buy - 1), 0)
        parts[0, d] = want @ move
        parts[1, d] = -want @ paid[d]
        parts[2, d] = -np.abs(want - held).sum() * cost
        held = np.where(gone, 0, want * (1 + move)) / (1 + parts[:, d].sum())
    return parts, slices.any(1)


def without_best(x):
    return np.sort(x)[: -max(1, len(x) // 100)].mean() * 365.25


def line(name, x, extra=""):
    mean, low, high = r.block_interval(x, tail=TAIL)
    half = len(x) // 2
    print(
        f"{name:24} {mean:+6.1%} [{low:+.1%}, {high:+.1%}] without best 1% of days "
        f"{without_best(x):+.1%} halves {x[:half].mean() * 365.25:+.0%} "
        f"{x[half:].mean() * 365.25:+.0%} {extra}"
    )


def main():
    kept = "--kept" in sys.argv
    seg = r.load(sys.argv[1])[kept]
    periods = ["C 2025-09 to 2026-10"] if kept else ["A 2019-2021", "B 2022-2023"]
    inside = np.any([r.in_period(seg, p) for p in periods], axis=0)

    def against_holding(name, target, hold, cost, periods=periods):
        r.COST = cost
        net, invested, _ = r.simulate(seg, target)
        r.COST = 0.0016
        gaps = []
        for p in periods:
            k = r.in_period(seg, p)
            gaps.append(net[k] - invested[k].mean() * hold[k])
            passive = r.summary(np.cumprod(1 + invested[k].mean() * hold[k]))
            print(
                f"{name:24} {p:21} {r.summary(np.cumprod(1 + net[k]))} | same share held {passive} "
                f"| invested {invested[k].mean():.0%}"
            )
        line(name + ", timing", np.concatenate(gaps))
        return net[inside].sum() / invested[inside].sum() * 1e4

    everyone, others = r.universe(seg), r.universe(seg, r.ORIGINAL)
    target, hold = btc_trend(seg)
    against_holding("1 BTC trend", target, hold, 0.0011)
    against_holding(
        "1b list, same brakes", brakes(seg, everyone), r.hold_return(seg, everyone), 0.0016
    )
    trend, hold = r.trend_target(seg, others), r.hold_return(seg, others)
    # decided at the close of day t, held on day t + 1
    weekend = np.array([d.weekday() in (3, 4) for d in seg["days"]])[:, None]
    a = against_holding("2 weekend trend", trend * weekend, hold, 0.0016)
    print("  the same votes on the other five days, for comparison")
    b = against_holding("  other five days", trend * ~weekend, hold, 0.0016)
    print(f"  per invested day: weekend {a:+.1f} bps, other days {b:+.1f} bps")

    seg = r.load(sys.argv[2])[kept]
    parts, active = carry(seg, ranking.funding(sys.argv[2], seg))
    first = np.flatnonzero(active)[0] + 7
    span = slice(first, len(active) - 3)
    x = parts.sum(0)[span]
    yearly = parts[:, span].mean(1) * 365.25
    line(
        "3 funding carry",
        x,
        f"| price {yearly[0]:+.0%} funding {yearly[1]:+.0%} costs {yearly[2]:+.0%} "
        f"| {r.summary(np.cumprod(1 + x))} | from {seg['days'][first]}, worst day {x.min():.0%}",
    )
    if not kept:
        old = np.array([d >= date(2022, 1, 1) for d in seg["days"]])[span]
        line("  2022-2023 only", x[old])


if __name__ == "__main__":
    np.seterr(invalid="ignore", divide="ignore")
    main()
