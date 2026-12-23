import sys; sys.path.insert(0,'research')
import numpy as np, daytrade as d
from numpy.lib.stride_tricks import sliding_window_view as win
data=d.load_all('2026-10'); n=len(data['BTCUSDT']['minute']); D=d.DAY; W=30
def q(x,p,days=W):            # percentile of the previous `days` full days, constant within a day
    m=n//D; g=x[:m*D].reshape(m,D); o=np.full(n,np.nan)
    for k in range(days,m): o[k*D:(k+1)*D]=np.nanpercentile(g[k-days:k],p)
    return o
S=d.shift_to_decision; F={}
for s in d.SYMBOLS:
    b=data[s]; c=b['close']; r1=d.log_return(c,1); r5=d.log_return(c,5); r60=d.log_return(c,60)
    sh1=b['taker']/np.maximum(b['quote'],1e-9); sh5=d.trailing_sum(b['taker'],5)/np.maximum(d.trailing_sum(b['quote'],5),1e-9)
    hi=d.trailing(b['high'],60,np.max); lo=d.trailing(b['low'],60,np.min); rg=(hi-lo)/c
    shock=r5<q(r5,1); prev=lambda x: np.r_[False,x[:-1]]
    f={}
    f['H1x']=shock; f['H1']=prev(shock)&(r1>0)&(sh1>.55)
    tight=prev(rg<q(rg,10)); f['H2']=tight&(c>np.r_[np.nan,hi[:-1]])&(sh5>.55)
    btc=d.log_return(data['BTCUSDT']['close'],1)
    f['H3']=(btc>q(btc,99.5))&(r1<btc/2) if s!='BTCUSDT' else np.zeros(n,bool)
    at=np.zeros(n,bool); t=np.arange(14*60+29,n,D); v=r60[t]
    for k in range(60,len(t)): at[t[k]]=v[k]<np.percentile(v[k-60:k],10)
    f['H4']=at
    w=d.log_return(c,7*D); e=np.zeros(n,bool); e[D-1::D]=w[D-1::D]>0; f['H5']=e
    for k,x in f.items(): F.setdefault(k,{})[s]=np.r_[False,x[:-1]]
days=np.arange(n//D+1); start=61*D
def run(h,k,syms):
    parts=[]
    for s in syms:
        i=d.pick_entries(F[k][s],h,start,n); o=data[s]['open']; parts.append((i,o[i+h]/o[i]-1))
    i=np.concatenate([a for a,_ in parts]); g=np.concatenate([b for _,b in parts]); 
    if len(i)<30: return print(f'{k:4} h={h:5} n={len(i)} too few')
    net=d.net_return(1.0,1+g,11.0); lo,hi=d.day_interval(net,i//D,days); drift=np.mean([np.nanmean(d.forward_return(data[s]['open'],h)[start:]) for s in syms])
    mo=np.array([d.BASE.toordinal()]) ; from datetime import date
    m=np.array([date.fromordinal(d.BASE.toordinal()+int(x)).strftime('%y%m') for x in i//D]); pos=sum(net[m==u].mean()>0 for u in np.unique(m))
    print(f'{k:4} h={h:5} {len(syms)} pairs n={len(i):5} days={len(np.unique(i//D)):3} gross={g.mean()*1e4:+7.1f} drift={drift*1e4:+6.1f} net={net.mean()*1e4:+7.1f} [{lo*1e4:+.1f},{hi*1e4:+.1f}] win={np.mean(net>0):.0%} months+ {pos}/{len(np.unique(m))}')
A=d.SYMBOLS; B=('BTCUSDT','ETHUSDT')
for k,hs,sy in (('H1',(90,30,240),B),('H1',(90,),A),('H1x',(90,30,240),B),('H1x',(90,),A),('H2',(60,30,120),A),('H3',(5,1,15),A[1:]),('H4',(120,60,240),A),('H5',(1440,4320,10080),A)):
    for h in hs: run(h,k,sy)
for s in A: print(s,'buy and hold %+.1f%%'%((data[s]['close'][-1]/data[s]['open'][start]-1)*100))
