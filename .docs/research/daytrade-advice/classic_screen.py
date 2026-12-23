# Usage: classic_screen.py <spot-1h-dir> <um-dev-dir>. Rules in classic.md.
import csv, datetime as dt, io, sys, zipfile
from pathlib import Path
import numpy as np
sys.path.insert(0, "research")
import daytrade as d
S = ("BTCUSDT", "ETHUSDT", "SOLUSDT", "XRPUSDT"); COST = 0.0011; YEAR = 8766
def ts(*a): return int(dt.datetime(*a, tzinfo=dt.UTC).timestamp())
def rows(p):
    z = zipfile.ZipFile(p); r = list(csv.reader(io.TextIOWrapper(z.open(z.namelist()[0])))); return r if r[0][0].isdigit() else r[1:]
def old(s):
    r = np.array([[float(x) for x in q[:6]] for p in sorted(Path(sys.argv[1]).glob(f"{s}-1h-*.zip")) for q in rows(p)])
    h = (r[:, 0] // 3600000).astype(int); a = np.full((ts(2024, 1, 1) // 3600 - h[0], 5), np.nan); a[h - h[0]] = r[:, 1:6]; return h[0], a
def recent(s, k):
    n = len(k["open"]) // 60; g = lambda c: k[c][:n * 60].reshape(n, 60)
    return ts(2025, 6, 1) // 3600, np.column_stack([g("open")[:, 0], g("high").max(1), g("low").min(1), g("close")[:, -1], g("quote").sum(1)])
def fill(a):  # exchange outages: flat candle at the last close, no volume
    a = a.copy()
    for i in np.flatnonzero(~np.isfinite(a).all(1)): a[i] = [a[i - 1, 3]] * 4 + [0]
    return a
def roll(x, w, f):
    o = np.full(len(x), np.nan)
    if len(x) >= w: o[w - 1:] = f(np.lib.stride_tricks.sliding_window_view(x, w), axis=1)
    return o
def lag(x, w=1): return np.r_[np.full(min(w, len(x)), np.nan), x[:-w]] if len(x) > w else np.full(len(x), np.nan)
def rsi(c, n=14):
    u = np.maximum(np.diff(c, prepend=c[0]), 0); v = np.maximum(-np.diff(c, prepend=c[0]), 0); o = np.full(len(c), np.nan); a = u[1:n + 1].mean(); b = v[1:n + 1].mean()
    for i in range(n + 1, len(c)): a = (a * (n - 1) + u[i]) / n; b = (b * (n - 1) + v[i]) / n; o[i] = 100 * a / (a + b) if a + b > 0 else 50
    return o
def hold(enter, leave, limit):
    w = np.zeros(len(enter)); on = False; since = 0
    for i in range(len(enter)):
        if on and (leave[i] or i - since >= limit): on = False
        elif not on and enter[i]: on = True; since = i
        w[i] = on
    return w
def rules(h0, a):
    o, hi, lo, c, v = a.T; n = len(c); first = (-h0) % 24; m = (n - first) // 24; D = first + 24 * np.arange(m) + 23  # last hour of each UTC day
    dc = c[D]; dh = hi[first:first + 24 * m].reshape(m, 24).max(1); dl = lo[first:first + 24 * m].reshape(m, 24).min(1)
    def daily(w, ready): x = np.zeros(n); k = np.searchsorted(D, np.arange(n), "right") - 1; ok = k >= 0; x[ok] = np.where(ready, w, 0)[k[ok]]; return x
    s50, s200, s100, r = roll(dc, 50, np.mean), roll(dc, 200, np.mean), roll(dc, 100, np.mean), rsi(dc)
    mom = dc / lag(dc, 28) - 1; wk = np.zeros(m); cur = 0
    for i in range(m):
        if ((h0 + D[i] + 1) // 24 + 3) % 7 == 0: cur = float(mom[i] > 0)   # Monday 00:00 UTC
        wk[i] = cur
    mid, sd = roll(c, 20, np.mean), roll(c, 20, np.std); rh = rsi(c)
    R = {"trend50_200": (daily(s50 > s200, np.isfinite(s200)), 200), "trend_don": (daily(hold(dc > lag(roll(dh, 20, np.max)), dc < lag(roll(dl, 10, np.min)), 10**9), np.ones(m, bool)), 21), "trend_mom28": (daily(wk, np.ones(m, bool)), 28),
        "swing": (daily(hold((dc > s100) & (r < 40), (r > 55) | (dc < s100), 15), np.ones(m, bool)), 100),
        "breakout": (hold((c > lag(roll(hi, 24, np.max))) & (v > 2 * lag(roll(v, 24, np.mean))), c < lag(roll(lo, 24, np.min)), 72), 2),
        "boll": (hold(c < mid - 2 * sd, c >= mid, 48), 2), "rsi": (hold(rh < 30, rh > 50, 48), 2)}
    return {k: (w, first + 24 * warm) for k, (w, warm) in R.items()}
def apply(w, o, cost):  # decided at the close of t, filled at open t+1, earns open t+1 -> t+2
    n = len(o); r = np.zeros(n); r[:-2] = o[2:] / o[1:-1] - 1; return w * r - np.abs(np.diff(w, prepend=0)) * cost, r
def trades(w, o, cost):
    e = np.diff(np.r_[0, w, 0]); i = np.flatnonzero(e > 0); j = np.flatnonzero(e < 0); k = j + 1 < len(o); i, j = i[k], j[k]; return o[j + 1] / o[i + 1] - 1 - 2 * cost
def grid(a, start, step=.01, N=10, reset=720, fee=.001):
    o, h, l, c, _ = a.T; n = len(c); w = np.zeros(n); net = np.zeros(n); fills = 0
    for b in range(start, n, reset):
        P = o[b] * (1 + step) ** np.arange(-N, N + 1); cash = .5 - .5 * COST; q = np.zeros(2 * N); q[N:] = .05 / o[b]; prev = 1.0
        for t in range(b, min(b + reset, n)):
            path = (o[t], l[t], h[t], c[t]) if c[t] > o[t] else (o[t], h[t], l[t], c[t]); x = path[0]
            for y in path[1:]:
                if y < x:
                    for k in np.flatnonzero((q == 0) & (P[:-1] >= y) & (P[:-1] < x)): q[k] = .05 / P[k]; cash -= .05 * (1 + fee); fills += 1
                else:
                    for k in np.flatnonzero((q > 0) & (P[1:] <= y) & (P[1:] > x)): cash += q[k] * P[k + 1] * (1 - fee); q[k] = 0; fills += 1
                x = y
            v = q.sum() * c[t]; eq = cash + v; w[t] = v / eq; net[t] = eq / prev - 1; prev = eq
        t = min(b + reset, n) - 1; net[t] -= w[t] * COST
    r = np.r_[0, c[1:] / c[:-1] - 1]; return w, net, r, fills
rng = np.random.default_rng(7)
def report(name, parts, tr, hours=YEAR):  # parts: per coin (absolute index, net, exposure, hold return)
    lo = min(p[0][0] for p in parts); hi = max(p[0][-1] for p in parts) + 1; M = np.full((3, len(parts), hi - lo), np.nan)
    for j, (i, net, w, r) in enumerate(parts): M[0, j, i - lo] = net; M[1, j, i - lo] = r; M[2, j, i - lo] = net - w.mean() * r
    net, r, tm = np.nanmean(M, 1); W = hours // 52; m = len(tm) // W; blk = np.nansum(tm[:m * W].reshape(m, W), 1)
    b = blk[rng.integers(0, m, (5000, m))].mean(1) * 52 * 100; L, H = np.percentile(b, [2.5, 97.5])
    f = lambda x: (np.cumprod(1 + np.nan_to_num(x)),); e, g = f(net)[0], f(r)[0]; dd = lambda e: (e / np.maximum.accumulate(np.r_[1, e])[1:] - 1).min() * 100; yr = len(net) / hours
    tx = f"{len(tr):5} trades net {np.mean(tr) * 1e4:+7.1f} bps win {np.mean(tr > 0):.0%}" if not np.isscalar(tr) else f"{tr:5} fills"
    print(f"{name:12} year {(e[-1] ** (1 / yr) - 1) * 100:+7.1f}% worst fall {dd(e):4.0f}% | hold {(g[-1] ** (1 / yr) - 1) * 100:+7.1f}% {dd(g):4.0f}% | in market {np.mean([p[2].mean() for p in parts]):4.0%} | timing {blk.mean() * 5200:+6.1f}%/y [{L:+.1f},{H:+.1f}] | {tx}")
hist = {s: (h, fill(a)) for s in S for h, a in [old(s)]}; now = d.load_all("2026-10"); rec = {s: (h, fill(a)) for s in S for h, a in [recent(s, now[s])]}
PER = (("A 2017-2021", hist, 0, ts(2022, 1, 1) // 3600), ("B 2022-2023", hist, ts(2022, 1, 1) // 3600, ts(2024, 1, 1) // 3600), ("C 2025-06 to 2026-10", rec, 0, 10**9))
# self-check: a rule that sees the next candle must win, the same rule one candle late must not
h, a = hist["BTCUSDT"]; ans = np.r_[a[2:, 0] / a[1:-1, 0] > 1, False, False].astype(float); assert apply(ans, a[:, 0], COST)[0].mean() > 0 > apply(lag(ans, 2) == 1, a[:, 0], COST)[0].mean()
for title, data, t0, t1 in PER:
    print("\n" + title); sets = {s: rules(*data[s]) for s in S}
    for k in list(sets["BTCUSDT"]) + ["grid"]:
        parts = []; tr = []; fills = 0
        for s in S:
            h, a = data[s]; n = len(a)
            if k == "grid":
                b = max(0, t0 - h); e = min(n, t1 - h)
                if e - b < 1000: continue
                w, net, r, x = grid(a[:e], b); fills += x; parts.append((np.arange(b, e) + h, net[b:e], w[b:e], r[b:e])); continue
            w, warm = sets[s][k]; b = max(warm, t0 - h); e = min(n, t1 - h) - 2
            if e - b < 1000: continue
            w = w.copy(); w[:b] = 0; w[e:] = 0; net, r = apply(w, a[:, 0], COST); parts.append((np.arange(b, e) + h, net[b:e], w[b:e], r[b:e])); tr.append(trades(w, a[:, 0], COST))
        report(k, parts, fills if k == "grid" else np.concatenate(tr))
print("\nscalp, 5 min futures 2022-2023"); parts = []; tr = []
for s in S:
    N = 730 * 288; a = np.full((N, 5), np.nan)
    for p in sorted(Path(sys.argv[2]).glob(f"{s}-5m-*.zip")):
        q = np.array([[float(x) for x in z[:6]] for z in rows(p)]); a[((q[:, 0] // 1000 - ts(2022, 1, 1)) // 300).astype(int)] = q[:, 1:6]
    a = fill(a); c = a[:, 3]; mid, sd = roll(c, 20, np.mean), roll(c, 20, np.std); w = hold(c < mid - 2 * sd, c >= mid, 12); w[-3:] = 0
    net, r = apply(w, a[:, 0], .0006); parts.append((np.arange(N), net, w, r)); tr.append(trades(w, a[:, 0], .0006))
report("scalp", parts, np.concatenate(tr), YEAR * 12)
