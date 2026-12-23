Tags: **M** measured; **S** sourced; **C** calculated; **O** opinion.

## 1. Day-trade robot
- **Scope [O]:** Binance spot, USDT pairs BTC/ETH/SOL/XRP, long or flat, no leverage, no overnight; horizon 30–240 min, 2–8 trades/day. [C] At 10 bps taker + 1 bp each side, break-even is ~22 bps; 1–5 min scalps rarely clear it.
- **1. Liquidation-cascade reversal [O]:** after a sharp fall, forced sellers exhaust and price snaps back. Counterparty: longs liquidated by the exchange. Killer: catching the knife; the tested model lost 187 bps/trade in crash windows [M].
- **2. Compression breakout [O]:** a tight, quiet range breaks with taker imbalance and book support; hold 30–120 min. Counterparty: range traders and makers positioned against the break. Killer: false breaks in chop.
- **3. BTC-to-alt lead-lag [O]:** an impulsive BTC move predicts ETH/SOL/XRP for 1–15 min. Counterparty: slower aggregators and discretionary flow. Killer: at 300 ms the move is priced.
- **4. Session/time-of-day reversion [O]:** US or Asian open overreaction fades. Counterparty: liquidity rebalancing. Killer: weak effect, few independent days, fees.
- **Verdict [M/O]:** the frozen test lost 6.6 bps/trade before costs, rank correlation ~0; 1–5 s delay changed nothing. I see no realistic retail edge today. Best honest use now: an evidence machine that measures costs and fills first; fund nothing that fails section 5.

## 2. Data and resources
- **Record first [O]:** top-20 book every 100 ms plus aggTrades for the four pairs; funding (8 h), open interest and liquidations on USD-M; then Bybit or OKX top book.
- **Free files [M]:** data.binance.vision, BTCUSDT 2026-12-20: spot aggTrades zip 13.6 MB; futures aggTrades 20.8 MB; 1 s klines 2.2 MB; 5 min metrics 11.6 KB; funding 897 B/month. Depth is absent, so record it live. [C] Four pairs of top-20 at 100 ms: ~1–3 GB/day raw, ~0.3–1 GB compressed; 30 days fit 290 GB.
- **Ownership:** collect records and timestamps; store serves only available_at data; strategies decide from Context with no IO; exec applies limits and paper orders; sim models latency, queue, spread, partial fills, fees.

## 3. Model and GPU
- **Start with LightGBM [O]:** 1 min bars plus a few book features, ~0.6–3 M symbol-minutes [C], target = net return over the horizon. [M] 1 M rows train in 3.4 s on CPU, 2.2 s in unconfirmed GPU mode.
- **6 GB VRAM** holds a small sequence net; data, not VRAM, is the limit. [O] Try one only on event data and after a simple model shows gross edge.
- **GPU pays only if** the edge is proven, sweeps block progress for hours [O]. Live inference stays on CPU: 0.008 ms for the new-coin tree model [M]; no GPU in the order path.

## 4. Speed
- [C] São Paulo–Tokyo round trip ~250–350 ms; order ack from home ~0.3–0.6 s. 0 ms needs colocation. [M] 1–5 s delay moved net from -28.6 to -28.2/-28.7 bps. At 30–240 min, 300 ms is noise; optimize fills.

## 5. Validation
- **Unseen data:** November–December are burned [M]. Freeze now; January–February 2027 is the only clean test; data to October 2026 is development only.
- **Trades [C]:** with per-trade SD ~100 bps, ~800 trades separate +10 bps from zero at 80% power (~200 for +20 bps). At 5/day: 40–160 trading days. Bootstrap by UTC day, not trade.
- **Costs [S]:** Spot taker 10 bps/side, 7.5 with BNB discount (binance.com/en/fee/schedule); measure spread and slippage from the book. Futures taker 5 bps, maker 2 bps.
- **Three results per trade:** estimated = decision price minus costs; simulated = recorded live book with queue, latency, partial fills; real = testnet/demo. Testnet has its own book: API plumbing only. Demo fills come from the venue's simulator. Ground truth: recorded book.
- **Kill number:** after 300 frozen out-of-sample trades and 30 days, if the best hypothesis has mean net at or below +5 bps, end the search. Real money needs CI lower bound above zero and beating flat.

## 6. How the user operates it
- **Expose:** on/off per robot; paper wallet start and reset; pairs from the four; amount per trade; daily loss limit; trading window; max open positions; presets (Cauteloso, Padrão, Agressivo) first, fields under Avançado.
- **Lock:** leverage 1, spot long-only, model, features, horizon, entry threshold, exit rules, costs, real money. Stop/target are strategy rules, not fields. Any change starts a new run version.

## 7. UI/UX for several robots
- **Wallet:** one virtual sub-wallet per robot by default; total at top; shared wallet optional, else one reset corrupts the other's history.
- **Screens:** Início; Robô; Trade; Comparar; Carteiras; Operar; Histórico; Ajuda. Saúde becomes a header chip; Controles and Configurar fold into Operar. Comparar uses same period and costs.
- **Names:** “Robô de day trade”, “Robô de moedas novas”, “Pausado”, “Em teste”, “Resultado depois das taxas”. Retire “paper”, “bps”, “confiança”.

Main screen, 1280×750:
```
Robôs: [Day trade · Em teste] [Moedas novas · Pausado]     USDT v
Carteira fictícia 100,00 USDT [Zerar]   Hoje +0,42%   Dados há 1 s
-------------------------------------------------------------------
DAY TRADE · Em teste [Pausar] | Resultado líquido (USDT) [7d|Teste]
100,00 -> 104,20   +4,2%      | ~~~~~~ chart ~~~~~~
Taxas 0,38 · Antes 1,80       | Taxas 0,38  Antes 1,80  Pior seq. -2,1%
-------------------------------------------------------------------
[Trades] [Posições] [Ordens] [Como foi calculado]
Início Par  Preço ent.->saída   Dur.  Líq.%   Líq.USDT  Taxas  Antes  Motivo
14:03  BTC  92.100->92.480      37m   +0,35%  +0,35     0,02   +0,39  Alvo
```
- **Remove:** Saúde/Controles from the sidebar; “Dinheiro real” card; “Confiança” and “Real na rede: ainda não medido” columns; second “Dia do robô” panel; developer units (“pontos-base”, “ms”, “strategies.toml”).

## 8. Trade table
- **Columns:** Início | Par | Lado | Preço entrada | Preço saída | Duração | Líquido % | Líquido USDT | Taxas | Antes das taxas | Motivo da saída | Execução. Twelve fit 1280 at 12–13 px. Details: quantities, fills, fee breakdown, spread, depth/queue, decision-to-fill and API ms, estimated/simulated/testnet, best/worst excursion, model version.
- **Validation numbers:** net per trade with CI; gross vs net; fees as share of gross profit; average win / average loss; profit factor; worst losing streak; max drawdown; time in market; fill rate; slippage vs estimate.

## 9. First two weeks
- **Days 1–2:** recorder + frozen protocol. Stop if gaps >1% or clock drift >100 ms.
- **Days 3–4:** cost/fill model vs recorded book; testnet API plumbing. Stop if estimated-vs-simulated gap >5 bps.
- **Days 5–7:** pre-register two hypotheses (cascade reversal, compression breakout), test to October 2026 only. Drop any with gross below 2× round-trip cost (44 bps spot) or under 100 dev trades.
- **Days 8–14:** paper live, frozen rules, 5 days, no tuning. Stop on any data gap or model mismatch, or if days 5–7 failed. Else start an 8-week frozen forward test.

**Three decisions I am most sure of**
1. No real money, no GPU; spot long/flat paper until out-of-sample proof.
2. Separate virtual wallets; forward-only test; November–December are burned.
3. The first week is measurement, not model hunting.

**Two I am least sure of**
1. Whether any hypothesis clears fees at 30–240 min; cascade data is not collected yet.
2. Whether top-20 book at 100 ms is enough for fill and queue simulation at our size.

**Only you can answer:** what monthly loss in reais is acceptable, and how many weeks can you run without changing the rules?
