# 28-day rule: weekday of decision, and compounded wealth with one untouched pot per coin (no free rebalancing).
import contextlib, io, sys
from pathlib import Path
g = {}
with contextlib.redirect_stdout(io.StringIO()): exec(compile((Path(__file__).parent / "classic_screen.py").read_text(), "classic_screen", "exec"), g)
np = g["np"]; C = .0011
def series(h0, a, wd, look=28):
    first = (-h0) % 24; m = (len(a) - first) // 24; o = np.r_[a[first::24, 0]][:m]   # open of each UTC day; decided on closes before it
    c = a[first + 23::24, 3][:m]; w = np.zeros(m); cur = 0; day = (h0 + first) // 24 + np.arange(m)
    for i in range(look + 1, m):
        if (day[i] + 3) % 7 == wd: cur = float(c[i - 1] / c[i - 1 - look] > 1)
        w[i] = cur
    return day, o, w
def wealth(o, w): r = np.r_[o[1:] / o[:-1] - 1, 0]; return np.cumprod(1 + w * r - np.abs(np.diff(w, prepend=0, append=0))[:-1] * C) 
def fixed(o, f): return 1 - f + f * o / o[0]
def match(o, target):  # starting share of BTC that ends with the same average invested share
    lo, hi = 0, 1
    for _ in range(40):
        f = (lo + hi) / 2; v = f * o / o[0]; lo, hi = (f, hi) if (v / (1 - f + v)).mean() < target else (lo, f)
    return f
yr = lambda e, n: (e[-1] ** (365.25 / n) - 1) * 100; dd = lambda e: (e / np.maximum.accumulate(e) - 1).min() * 100
for title, data, t0, t1 in g["PER"]:
    print("\n" + title)
    for name, coins in (("BTC", ("BTCUSDT",)), ("four coins", g["S"])):
        T = []; Y = []
        for wd in range(7):
            E = []; F = []; H = []; tm = []
            for s in coins:
                h, a = data[s]; day, o, w = series(h, a, wd); k = (day >= t0 / 24) & (day < t1 / 24) & (np.arange(len(day)) > 28); o, w = o[k], w[k]
                if len(o) < 100: continue
                r = np.r_[o[1:] / o[:-1] - 1, 0]; tm.append((w * r - w.mean() * r - np.abs(np.diff(w, prepend=0)) * C).mean() * 36525); n = len(o)
                E.append((n, wealth(o, w), fixed(o, match(o, w.mean())), o / o[0]))
            T.append(np.mean(tm)); L = max(e[0] for e in E); tot = [sum(np.r_[np.ones(L - e[0]), e[j]] for e in E) / len(E) for j in (1, 2, 3)]; Y.append([yr(x, L) for x in tot] + [dd(x) for x in tot])
        y = np.array(Y); print(f"{name:10} timing by weekday Mon..Sun", " ".join(f"{t:+.0f}" for t in T), f"mean {np.mean(T):+.1f} | mean over weekdays: rule {y[:,0].mean():+.0f}%/y fall {y[:,3].mean():.0f}% | fixed, same exposure {y[:,1].mean():+.0f}% {y[:,4].mean():.0f}% | full {y[:,2].mean():+.0f}% {y[:,5].mean():.0f}%")
