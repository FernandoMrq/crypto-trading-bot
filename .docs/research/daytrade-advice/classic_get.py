import hashlib, sys, urllib.error, urllib.request
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
R = Path(sys.argv[1]); B = "https://data.binance.vision/data/spot/monthly/klines/"
J = [(s, f"{y}-{m:02d}") for s in ("BTCUSDT", "ETHUSDT", "SOLUSDT", "XRPUSDT") for y in range(2017, 2024) for m in range(1, 13)]
def get(u):
    for _ in range(3):
        try: return urllib.request.urlopen(urllib.request.Request(u, headers={"User-Agent": "dataset-download"}), timeout=20).read()
        except urllib.error.HTTPError as e:
            if e.code == 404: return None
        except OSError: pass
    return False
def one(j):
    n = f"{j[0]}-1h-{j[1]}.zip"; f = R / n
    if f.exists(): return "have"
    b = get(f"{B}{j[0]}/1h/{n}")
    if b is None: return "not listed"
    c = get(f"{B}{j[0]}/1h/{n}.CHECKSUM")
    if not b or not c or hashlib.sha256(b).hexdigest() != c.split()[0].decode(): return "bad"
    f.write_bytes(b); return "ok"
R.mkdir(parents=True, exist_ok=True)
with ThreadPoolExecutor(16) as ex: print(Counter(ex.map(one, J)))
