import hashlib,sys,urllib.request,zipfile,datetime as dt
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
R=Path(sys.argv[1]); B='https://data.binance.vision/data/futures/um/'; S=('BTCUSDT','ETHUSDT','SOLUSDT','XRPUSDT')
J=[]
for s in S:
    for y in (2022,2023):
        for m in range(1,13):
            J+=[f'monthly/klines/{s}/5m/{s}-5m-{y}-{m:02d}.zip',f'monthly/fundingRate/{s}/{s}-fundingRate-{y}-{m:02d}.zip']
    d=dt.date(2022,1,1)
    while d<dt.date(2024,1,1): J.append(f'daily/metrics/{s}/{s}-metrics-{d}.zip'); d+=dt.timedelta(1)
def get(u):
    for k in range(3):
        try: return urllib.request.urlopen(urllib.request.Request(B+u,headers={'User-Agent':'dataset-download'}),timeout=20).read()
        except urllib.error.HTTPError as e:
            if e.code==404: return None
        except Exception: pass
    return False
def one(p):
    f=R/p.rsplit('/',1)[1]
    if f.exists(): return 'have'
    b=get(p)
    if b is None: return '404 '+p
    c=get(p+'.CHECKSUM')
    if not b or not c or hashlib.sha256(b).hexdigest()!=c.split()[0].decode(): return 'bad '+p
    t=f.with_suffix('.part'); t.write_bytes(b); 
    if zipfile.ZipFile(t).testzip(): return 'bad '+p
    t.rename(f); return 'ok'
R.mkdir(parents=True,exist_ok=True)
with ThreadPoolExecutor(24) as ex: out=list(ex.map(one,J))
from collections import Counter
print(Counter(o.split()[0] for o in out)); print([o for o in out if o[:3] in('404','bad')][:12])
