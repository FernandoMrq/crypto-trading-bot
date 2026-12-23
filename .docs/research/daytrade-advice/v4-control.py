import sys, warnings
import numpy as np
sys.path.insert(0, "."); warnings.filterwarnings("ignore"); np.seterr(all="ignore")
import robots as r
seg = r.load(sys.argv[1])[0]; u = r.universe(seg); hold = r.hold_return(seg, u); vol = r.features(seg, u)[2]
P = r.LEARNER[:2]
scores, _, _ = r.walk_forward([seg], [u], r.Ridge, True); s = scores[0]
run = lambda n, t, tail=2.5/6: (r.report(n, [(seg, r.simulate(seg, t), hold)], P, tail=tail), r.simulate(seg, t)[0])[1]
v4 = run("v4, tail for 6 tries", r.careful(seg, u, s, vol, True))
# control: no model. every coin of the list gets the same share, same brakes
tradable = np.vstack([u[1:], u[-1:]])
eq = np.where(tradable & np.isfinite(vol), 1.0, np.nan)
def flat(gate):
    old = r.learner_target
    r.learner_target = lambda seg, score, vol, **k: np.where(np.isfinite(score), np.minimum(1, .04/vol)/30, 0)
    try: return r.careful(seg, u, eq, vol, gate)
    finally: r.learner_target = old
ctl = run("no model, same brakes", flat(True))
rng = np.random.default_rng(5); luck = []
for i in range(60):  # random picks among as many positive scores
    fake = np.where(np.isfinite(s), rng.permuted(np.where(np.isfinite(s), s, np.nan), axis=1), np.nan)
    ok = np.isfinite(s); fake = np.full(s.shape, np.nan)
    # keep one random order per coin for weeks: shuffle coins within day by a slowly changing key
    if i % 1 == 0:
        key = rng.normal(size=(len(s)//7+1, s.shape[1])).repeat(7, 0)[:len(s)]
        for t in range(len(s)):
            j = np.flatnonzero(ok[t])
            if len(j): fake[t, j[np.argsort(key[t, j])]] = np.sort(s[t, j])
    n, inv, _ = r.simulate(seg, r.careful(seg, u, fake, vol, True))
    luck.append([r.block_interval((n - inv[r.in_period(seg, p)].mean()*hold)[r.in_period(seg, p)], draws=2)[0] for p in P])
luck = np.array(luck); print("random picks, same brakes: timing mean", luck.mean(0).round(3), "sd", luck.std(0).round(3), "max", luck.max(0).round(3))
k = r.in_period(seg, P[0]) | r.in_period(seg, P[1])
print("model minus no-model (per year)", [f"{x:+.1%}" for x in r.block_interval((v4 - ctl)[k])])
d = np.array([x.year for x in seg["days"]])
for y in range(2019, 2024): print(y, f"v4 {np.prod(1+v4[(d==y)&k])-1:+.1%}  no model {np.prod(1+ctl[(d==y)&k])-1:+.1%}  hold list {np.prod(1+hold[(d==y)&k])-1:+.1%}")
