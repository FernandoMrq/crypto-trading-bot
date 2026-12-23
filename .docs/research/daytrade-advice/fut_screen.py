import io,sys,zipfile,datetime as dt,csv
import numpy as np, lightgbm as lgb
from pathlib import Path
U=Path(sys.argv[1]); S=('BTCUSDT','ETHUSDT','SOLUSDT','XRPUSDT'); T0=int(dt.datetime(2022,1,1,tzinfo=dt.UTC).timestamp()); N=730*288; D=288
def rows(p):
    z=zipfile.ZipFile(p); r=list(csv.reader(io.TextIOWrapper(z.open(z.namelist()[0])))); return r[1:] if not r[0][0][:1].isdigit() else r
def ffill(x,lim):
    i=np.where(np.isfinite(x),np.arange(len(x)),-1); i=np.maximum.accumulate(i); o=np.where(i>=0,x[i],np.nan); o[np.arange(len(x))-i>lim]=np.nan; return o
def load(s):
    k={c:np.full(N,np.nan) for c in('open','high','low','close','quote','taker','oi','ls_top','ls_all','fund')}
    for y in(2022,2023):
        for m in range(1,13):
            for r in rows(U/f'{s}-5m-{y}-{m:02d}.zip'):
                i=(int(r[0])//1000-T0)//300
                for c,j in(('open',1),('high',2),('low',3),('close',4),('quote',7),('taker',10)): k[c][i]=float(r[j])
            for r in rows(U/f'{s}-fundingRate-{y}-{m:02d}.zip'):
                i=(int(r[0])//1000-T0)//300
                if 0<=i<N: k['fund'][i]=float(r[2])
    for p in sorted(U.glob(f'{s}-metrics-*.zip')):
        for r in rows(p):
            i=(int(dt.datetime.fromisoformat(r[0]).replace(tzinfo=dt.UTC).timestamp())-T0)//300
            if 0<=i<N:
                for c,j in(('oi',2),('ls_top',5),('ls_all',6)):
                    try:
                        v=float(r[j]); 
                        if v>0: k[c][i]=v
                    except (ValueError,IndexError): pass
    miss={c:round(float(np.mean(~np.isfinite(k[c])))*100,2) for c in('open','oi','ls_all')}
    k['paid']=np.cumsum(np.nan_to_num(k['fund'])); 
    for c in('open','close','high','low'): k[c]=ffill(k[c],12)
    for c in('oi','ls_top','ls_all'): k[c]=np.r_[np.nan,ffill(k[c],12)[:-1]]   # one extra bar of delay
    k['frate']=ffill(k['fund'],10**6); print(s,'missing %',miss,'funding rows',int(np.isfinite(k['fund']).sum())); return k
X={s:load(s) for s in S}
def lag(x,w): o=np.full(N,np.nan); o[w:]=x[:-w]; return o
def lr(x,w): return np.log(x/lag(x,w))
def pct(x,p,days=60):
    g=x.reshape(-1,D); o=np.full(N,np.nan)
    for d in range(days,len(g)): o[d*D:(d+1)*D]=np.nanpercentile(g[d-days:d],p)
    return o
def rsum(x,w): c=np.cumsum(np.r_[0,np.nan_to_num(x)]); o=np.full(N,np.nan); o[w-1:]=c[w:]-c[:-w]; return o
rules={}; feats={}
for s in S:
    k=X[s]; c=k['close']; r1=lr(c,1); sd=np.sqrt(rsum(r1**2,D)/D*3); r15=lr(c,3); r60=lr(c,12); r24=lr(c,D); oi24=lr(k['oi'],D); oi30=lr(k['oi'],6); f=k['frate']
    hot=oi24>pct(oi24,80); a=np.where(hot&(f>pct(f,90)),-1,np.where(hot&(f<pct(f,10)),1,0)); sig={'F1':a,'F1b':np.where(a*r60>0,a,0)}
    sig['F2']=np.where((r15<-5*lag(sd,3))&(oi30<-.01),1,np.where((r15>5*lag(sd,3))&(oi30<-.01),-1,0))
    grid=np.zeros(N,bool); grid[47::48]=True; b=grid&(np.abs(r24)>pct(np.abs(r24),70)); sig['F3']=np.where(b,np.sign(np.nan_to_num(r24)),0); sig['F3b']=np.where(oi24>0,sig['F3'],0)
    rules[s]={n:np.r_[0,v[:-1]].astype(int) for n,v in sig.items()}
    q=rsum(k['quote'],12); F=[lr(c,w) for w in(1,3,12,48,D)]+[lr(k['oi'],w) for w in(6,12,48,D)]+[f,k['ls_top'],k['ls_all'],lr(k['ls_all'],D),rsum(k['taker'],12)/q,rsum(k['taker'],D)/rsum(k['quote'],D),sd,np.sqrt(rsum(r1**2,12)/12)/np.sqrt(rsum(r1**2,D)/D),q/(rsum(k['quote'],D)/24)]
    feats[s]=np.vstack([np.full((1,len(F)),np.nan),np.column_stack(F)[:-1]])
def trade(sig,h,a,b):
    P=[]
    for s in S:
        free=a; o=X[s]['open']; paid=X[s]['paid']
        for i in np.flatnonzero(sig[s][a:b-h])+a:
            if i<free or not np.isfinite(o[i]*o[i+h]): continue
            d=sig[s][i]; g=d*(o[i+h]/o[i]-1); P.append((i,d,g,g-d*(paid[i+h]-paid[i])-.0012)); free=i+h   # funding stamped at entry's own bar is not charged
    return np.array(P)
rng=np.random.default_rng(7)
def show(n,h,t,a,b):
    if len(t)<30: return print(f'{n:4} h={h/12:4.0f} n={len(t)} too few')
    day=(t[:,0]//D).astype(int); A,B=a//D,b//D; tot=np.bincount(day-A,t[:,3],B-A); cnt=np.bincount(day-A,minlength=B-A); w=rng.integers(0,B-A,(5000,B-A)); m=tot[w].sum(1)/np.maximum(cnt[w].sum(1),1); lo,hi=np.percentile(m,[2.5,97.5])
    y=[t[(t[:,0]>=u)&(t[:,0]<v),3].mean()*1e4 if ((t[:,0]>=u)&(t[:,0]<v)).any() else float('nan') for u,v in((0,365*D),(365*D,N))]
    print(f'{n:4} h={h/12:4.0f} n={len(t):5} days={len(set(day)):3} long={np.mean(t[:,1]>0):.0%} gross={t[:,2].mean()*1e4:+6.1f} net={t[:,3].mean()*1e4:+6.1f} [{lo*1e4:+.1f},{hi*1e4:+.1f}] 2022 {y[0]:+.1f} 2023 {y[1]:+.1f} win={np.mean(t[:,3]>0):.0%}', 'PASS' if lo>0 and t[:,2].mean()>.0012 else '')
for n,hs in(('F1',(96,48,288)),('F1b',(96,48,288)),('F2',(12,48,96)),('F3',(96,48,288)),('F3b',(96,48,288))):
    for h in hs: show(n,h,trade({s:rules[s][n] for s in S},h,60*D,N),60*D,N)
h=96; Y={s:np.r_[X[s]['open'][h:]/X[s]['open'][:-h]-1,np.full(h,np.nan)] for s in S}; cut=365*D
xs=[];ys=[]
for j,s in enumerate(S):
    i=np.arange(2*D,cut-h); i=i[np.isfinite(Y[s][i])]; xs.append(np.c_[feats[s][i],np.full(len(i),j)]); ys.append(Y[s][i])
Xt=np.vstack(xs); yt=np.concatenate(ys); m=lgb.train(dict(objective='l2',num_leaves=15,learning_rate=.02,min_child_samples=2000,verbose=-1,num_threads=6,seed=7),lgb.Dataset(Xt,yt),100); pt=m.predict(Xt); lo,hi=np.percentile(pt,[2,98]); sg={};C=[]
for j,s in enumerate(S):
    p=m.predict(np.c_[feats[s],np.full(N,j)]); sg[s]=np.where(p>hi,1,np.where(p<lo,-1,0)); i=np.arange(cut+h,N-h); ok=np.isfinite(Y[s][i]); C.append(np.corrcoef(np.argsort(np.argsort(p[i][ok])),np.argsort(np.argsort(Y[s][i][ok])))[0,1])
print('trees rows',len(yt),'rank corr 2023',[round(float(c),3) for c in C]); show('T',h,trade(sg,h,cut+h,N),cut,N)
# positive control: the same engine fed with the answer must win
show('ctl',h,trade({s:np.sign(np.nan_to_num(Y[s])).astype(int) for s in S},h,60*D,N),60*D,N)
