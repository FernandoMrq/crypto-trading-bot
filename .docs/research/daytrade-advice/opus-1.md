# Day-trade robot: Opus 5.6, first answer

**[M]** measured, **[S]** sourced, **[O]** opinion. bps = 0.01%. My price checks are exploratory and stop at October 2026.

## 1. The robot

**I see no realistic retail edge at 1 to 60 minutes [O].** The study lost 6.6 bps before costs [M: daytrade-scenarios.md]. Of Brazilians who day-traded equity futures for over 300 days, 97% lost [S: [SSRN](https://papers.ssrn.com/sol3/papers.cfm?abstract_id=3423101)].

**Trade on paper:** Binance USDT perpetual futures, BTC/ETH/SOL/XRP, both sides, no leverage, held 4 to 24 h.

- **Fees:** futures about 2 maker / 5 taker bps, spot about 10 [S, dated: [Finder](https://www.finder.com/binance-futures-fees)]. Taker round trip with slippage: about 12 against 22.
- **Horizon:** BTC's average move is 8 bps in 5 min, 28 in 1 h, 57 in 4 h [M: 1m cache].
- **Legal catch:** Binance says it cannot offer derivatives directly to Brazilian residents; eligible customers may use a separate Abu Dhabi account [S: [crypto.news](https://crypto.news/binance-to-cut-8-services-and-22-tokens-in-brazil/)].

| Rank | Hypothesis | Who loses | What kills it |
|---|---|---|---|
| 1 | **Crowded side unwinds**: extreme open interest, funding and taker flow | Leveraged traders forced out | Net at or below zero in the sealed test |
| 2 | **Rebound after forced selling** | Liquidated longs | 60 min after 15-min falls over 5 sd: +2 to +26 bps gross, every interval crosses zero [M] |
| 3 | **Trend, 4 to 24 h** | Late reactors | Daily long/flat proxy: Sharpe -1.4 to +0.3 [M] |
| 4 | **BTC leads the others by seconds** | Slow quotes | Entering 1 s after a 5 bps BTC jump earns at most 0.2 bps in 5 s [M: October] |

Market making is out: spot spreads are under 2 bps [M: one snapshot], the fee is 10.

**Best honest use [O]:** reject ideas cheaply; the robot stays flat unless one passes.

## 2. Data and resources

| Order | Data | Free source | Size |
|---|---|---|---|
| 1 | Open interest and long/short ratios, 5 min | data.binance.vision, BTC from 2020, SOL from 2021 | 0.01 MB/day/pair [M] |
| 2 | Funding, premium, futures 1m candles | same | about 0.1 MB/day/pair [M] |
| 3 | Futures trades, aggregated | same | 4 to 32 MB/day/pair [M] |
| 4 | Live book, 100 ms, 4 pairs | WebSocket, record it yourself | about 0.5 GB/day spot, 1.1 futures, compressed [M: 40 s sample] |

- **Liquidations:** the archive folder is empty [M]; record live. Skip other exchanges.
- **Book:** record only if the sealed test passes; both feeds fill 290 GB in six months.
- **Who does what:** `collect` stores, `strategies` decides, risk vetoes, `sim` fills, `exec` keeps the wallet. Shorts and funding need new `core` types.

## 3. Model and GPU

- **Now: rules first, then small trees.** Five years of 5-min rows for 4 pairs is about 2.1 million; 1 million trained in 3.4 s on CPU [M: brief].
- **GPU: no.** It saved 1.2 s per million rows [M: brief].
- **When it would pay [O]:** a sequence model on the raw book (about 3.5 million rows/day), after trees on the same book show an edge. 6 GB fits one.
- **Live: never.** The model takes 0.008 ms; the network takes 272.

## 4. Speed

- **Measured from this machine:** market data arrives about 130 ms old; a request round trip takes 272 ms (spot) or 349 ms (futures). Event to order arrival: roughly 0.3 s [O].
- **"0 ms" does not exist.** The closest is a rented server beside the exchange, against professionals.
- **It does not matter here:** 5 s of delay changed nothing [M: study].

## 5. Validation

1. **Unseen data exists today:** January 2022 to May 2025. Develop on 2022 and 2023; seal January 2024 to May 2025. Write the rules first.
2. **One opening, at most three hypotheses**, intervals by day, corrected for three attempts.
3. **Trades needed:** 4 h returns vary about 130 bps [M: ETH]. Proving 20 bps net takes about 330 independent trades; 10 bps takes about 1,325. Coins move together, so more.
4. **Costs:** 5 bps per side, 1 bp slippage, real funding; repeat with doubled slippage.

| Number | Source |
|---|---|
| Estimated | Model, before entry |
| Simulated | Live book walked at the arrival time |
| Real | Locked. Demo Mode measures API time and rejections, never profit |

Demo Mode mirrors live prices, Testnet does not [S: [docs](https://developers.binance.com/docs/binance-spot-api-docs/demo-mode/general-info)]. Assume taker fills; skip queue simulation.

**The number that ends it:** sealed test, at least 400 trades, corrected lower bound of net gain per trade **at or below 0 bps**. All three fail: close day trade. Live paper proves plumbing, not profit.

## 6. How the user operates

**Three presets plus four fields.** Every change starts a new test.

- **Presets:** Cauteloso, Normal, Ativo. They change amount and simultaneous positions, not the signal.
- **Fields:** pairs, amount per trade, daily loss limit, allowed hours.
- **Visible but locked:** stop, target, holding time, minimum signal, fees, model.
- **Always locked:** real money, leverage.

## 7. UI for several robots

- **On/off:** one switch per robot. Off stops new entries; open positions close by their rules. "Fechar tudo agora" is separate and asks first.
- **Wallets:** one per robot, own starting value and reset.
- **Names:** "Moedas novas", "Day trade". States: Ligado, Pausado, Parado, Com problema.
- **Evidence badge:** "Sem vantagem comprovada" beside every profit. Moedas novas shows +274%; its study says "not established".
- **Compare:** return, worst fall, trades; same dates only.

**Screens:** Robôs (first), Robô (Resumo, Trades, Ajustes), Testes, Saúde. Controles dissolves into these; the real-money lock moves to Ajustes.

```
+----------+-----------------------------------------------------------+
|cryptobot | DINHEIRO FICTÍCIO    Dados há 2 s         [USDT | BNB]    |
|          +-----------------------------------------------------------+
|> Robôs   | Total 1.000,00     Hoje 0,00     Abertas 0                |
|  Testes  +----------------------------+------------------------------+
|  Saúde   | DAY TRADE       [Ligado o] | MOEDAS NOVAS   [o Pausado]   |
|          | Carteira 500,00            | Carteira 500,00              |
|          | Hoje 0,00   Pior queda 0%  | Hoje 0,00   Pior queda 0%    |
|          | ! Sem vantagem comprovada  | ! Sem vantagem comprovada    |
|          | [Abrir]        [Ajustes]   | [Abrir]        [Ajustes]     |
|          +----------------------------+------------------------------+
|          | Resultado: uma linha por robô             [7 dias|Tudo]   |
|          +-----------------------------------------------------------+
|          | Últimos trades (5)                        [Ver todos]     |
+----------+-----------------------------------------------------------+
```

**Remove:**

- **Robô ao vivo:** gross profit and loss tiles, small print, candles on accumulated result (use a line), the "ainda não medido" column.
- **Controles:** folder path, service names, repeated warnings, duplicate pause button.
- **Configurar:** `.toml` names, milliseconds and "pontos-base" (show s and %), the "Em breve" items.

## 8. Trade table

About 1,050 points are usable:

| Par | Lado | Entrada | Duração | Valor | Preço entrada | Preço saída | Custos | Resultado | % | Saída por |
|---|---|---|---|---|---|---|---|---|---|---|
| 80 | 80 | 110 | 80 | 80 | 110 | 110 | 80 | 110 | 70 | 120 |

- **Details:** estimated against simulated, slippage, funding, API times, best and worst point, signal reasons, model version, chart.
- **Validation numbers, in order:** net bps per trade with interval, trades done against needed, costs as share of gross gain, average gain against average loss, worst fall, worst losing streak, result without the best five trades. Win rate last.

## 9. First two weeks

| Step | Work | Stop if |
|---|---|---|
| 1 | Download futures candles, open interest, funding for 2022 to 2025 | Gaps over 2% of days |
| 2 | Write rules, costs and the ending number; commit | User disagrees with the number |
| 3 | Test hypotheses 1 to 3 as rules, then trees, on 2022 and 2023 | None beats 12 bps gross |
| 4 | Open the sealed period once | Lower bound at or below 0 |
| 5 | Only then: record the live book, run paper for 7 days | Simulated differs from estimated cost by over 3 bps |

The Robôs screen can proceed in parallel.

## Closing

**Most sure:** no GPU; no spending on speed; one wallet per robot.

**Least sure:** futures over spot, given Brazilian access; that hypothesis 1 has any edge (I would guess under 10%).

**Only the user can answer:** if the sealed test says no, will you accept a day-trade robot that stays off?
