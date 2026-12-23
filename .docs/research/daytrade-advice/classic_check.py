# 1. The grid on a price with no trend must lose about its fees. 2. After the fact: trend rules over the three periods together.
import contextlib, io, sys
from pathlib import Path
g = {}
with contextlib.redirect_stdout(io.StringIO()): exec(compile((Path(__file__).parent / "classic_screen.py").read_text(), "classic_screen", "exec"), g)
np = g["np"]; rng = np.random.default_rng(1); T = []; F = []; K = 480  # steps per hour: big jumps past an order look like losses
for _ in range(40):
    n = 8760; x = np.exp(np.cumsum(rng.normal(-2.4e-5 / K, (4.8e-5 / K) ** .5, n * K))) * 100; b = x.reshape(n, K); o = np.r_[100, b[:-1, -1]]
    a = np.column_stack([o, np.maximum(b.max(1), o), np.minimum(b.min(1), o), b[:, -1], np.ones(n)]); w, net, r, fills = g["grid"](a, 0); T.append((net - w.mean() * r).sum() * 100); F.append(fills * .05 * .1)
print(f"grid without trend: timing {np.mean(T):+.1f}%/y +- {np.std(T) / 40**.5:.1f}, fees paid {np.mean(F):.1f}%/y")
for k in ("trend_mom28", "trend_don", "trend50_200", "breakout"):
    out = []
    for _, data, t0, t1 in g["PER"]:
        P = []
        for s in g["S"]:
            h, a = data[s]; w, warm = g["rules"](h, a)[k]; b = max(warm, t0 - h); e = min(len(a), t1 - h) - 2
            if e - b < 1000: continue
            w = w.copy(); w[:b] = 0; net, r = g["apply"](w, a[:, 0], .0011); z = np.full(e + h - max(t0, h), np.nan); q = net[b:e] - w[b:e].mean() * r[b:e]; z[len(z) - len(q):] = q; P.append(z)
        m = max(map(len, P)); M = np.full((len(P), m), np.nan)
        for j, z in enumerate(P): M[j, m - len(z):] = z
        t = np.nan_to_num(np.nanmean(M[:, np.isfinite(M).any(0)], 0)); c = len(t) // 168; out.append(t[:c * 168].reshape(c, 168).sum(1))
    v = np.concatenate(out); B = v[rng.integers(0, len(v), (10000, len(v)))].mean(1) * 5200; top = np.sort(v)[:-5]
    print(f"{k:12} {len(v)} weeks timing {v.mean() * 5200:+.1f}%/y [{np.percentile(B, 2.5):+.1f},{np.percentile(B, 97.5):+.1f}] share below zero {np.mean(B <= 0):.3f} | without the 5 best weeks {top.mean() * 5200:+.1f}")
