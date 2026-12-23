# How much of the 24 h "crowded side" result comes from single trades and one week.
import contextlib, datetime as dt, io, sys
from pathlib import Path
src = (Path(__file__).parent / "fut_screen.py").read_text().split("h=96; Y=")[0]
g = {}
with contextlib.redirect_stdout(io.StringIO()):
    exec(compile(src, "fut_screen", "exec"), g)
np, S, D, T0, N = g["np"], g["S"], g["D"], g["T0"], g["N"]
for name, h in (("F1", 288), ("F1", 96)):
    rows = []
    for s in S:
        zero = {x: np.zeros(N, int) for x in S}; zero[s] = g["rules"][s][name]
        rows += [(int(i), s, int(d), gr * 1e4, net * 1e4) for i, d, gr, net in g["trade"](zero, h, 60 * D, N)]
    net = np.array([r[4] for r in rows]); t = np.array([r[0] for r in rows]); order = np.argsort(-net)
    print(name, h // 12, "h n", len(net), "mean %+.1f median %+.1f sd %.0f" % (net.mean(), np.median(net), net.std()))
    for j in order[:5]:
        r = rows[j]; print("  ", dt.datetime.fromtimestamp(T0 + r[0] * 300, dt.UTC).strftime("%Y-%m-%d %H:%M"), r[1], r[2], "gross %+.0f net %+.0f share of total %.0f%%" % (r[3], r[4], 100 * r[4] / net.sum()))
    for k in (1, 5): print("   without best", k, "%+.1f" % net[order[k:]].mean())
    a = (dt.datetime(2022, 11, 6, tzinfo=dt.UTC).timestamp() - T0) // 300; w = (t >= a) & (t < a + 14 * D)
    print("   without 6-19 Nov 2022 %+.1f (%d trades removed)" % (net[~w].mean(), w.sum()))
