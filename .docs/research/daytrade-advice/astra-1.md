# Day trade · Is one more experiment worth it?

**O = opinion**, including proposed settings, estimates and mockups. **M = measured** at the named source. **S = sourced** via linked Binance documentation (direct web search) or the [dispatch](astra-spec.md).

## 1. Robot

**M** [Scenario study, pooled and stress tables](../../.docs/research/daytrade-scenarios.md) · 601 trades averaged **−28.6 basis points** after costs (95% interval −41.0 to −14.5), −6.6 before costs. Even the best trading session averaged −5.0 net. Crash windows averaged −186.6. One basis point equals 0.01%.

**O** I see no realistic profit case today. Retire that signal. Spend two weeks trying to disprove **one** new idea. Keep the execution recorder as the useful outcome if it fails.

**O** Binance Spot, BTC/USDT and ETH/USDT, buy or hold cash. No borrowing or futures. On each closed minute, flag a five-minute return below its trailing 30-day first percentile. Require the **next** minute to close higher with aggressive buyers taking over 55% of volume. Enter after confirmation, exit after 90 minutes. One position per pair.

**O** Forced sellers may accept a temporary discount to raise cash. Returning buyers could capture it. Fresh bad news kills the rebound. Reject if recovery cannot cover roughly 0.22% round trip or confirmation adds nothing versus the same shocks without that filter.

## 2. Data and resources

**S** Free [Binance archives](https://github.com/binance/binance-public-data) include minute bars with aggressive buy volume and aggregated trades. [Public WebSocket](https://developers.binance.com/docs/binance-spot-api-docs/web-socket-streams) offers five levels per side every 100 ms.

**O** Reuse local bars first. Record both pairs’ closed minutes and `depth5@100ms` now. Budget 2 × 10 × 86,400 × 192 bytes ≈ **332 MB/day** packed, 60 GB over 180 days before overhead. Include receipt time and update ID. Verify actual disk growth after one day. Download aggregated trades only to investigate disputed fills. Skip full depth, liquidations, funding and other venues.

**O** Follow [CLAUDE.md](../../CLAUDE.md). `collect` timestamps, `store` persists, `strategies` decides through point-in-time `Context`, `core` checks limits, `exec` runs paper orders through `sim`. Closing egui leaves exits running.

## 3. Model and GPU

**S** Dispatch benchmarks on new coins give 0.008 ms inference, 0.9 ms decision. Million-row training took 3.4 s CPU versus 2.2 s GPU mode, device unverified.

**O** Start with the rule. Only if promising, compare shallow LightGBM on roughly 300k five-minute samples across 17 months using returns, volatility, volume and buyer share. Predict 90-minute return. Train offline on four CPU threads, infer via tract on CPU. Skip sequence networks. Six GB changes nothing here. Revisit if repeated training takes hours and verified NVIDIA runs halve total time at equal accuracy.

## 4. Speed

**M** Workspace → [Binance ping](https://developers.binance.com/docs/binance-spot-api-docs/rest-api/general-endpoints), 23 Dec 2026, curl IPv4, 20 warm HTTPS requests, all HTTP 200. Median **271 ms**, p95 **276 ms**, worst 362 ms. No order timing measured. Study results moved only 0.5 basis points across 1–5 seconds of delay.

**O** Budget seconds for minute decisions. Zero remote latency is impossible. Nearby hosting could shorten transit. Skip it. Log feed age, decision time and API round trip separately, including p95 and outages.

## 5. Validation

**O** Treat everything through December as development. Freeze one rule, costs, code and limits before January 2027. Seal January–June results until one final review. Purge 90 minutes across training boundaries. Compare with cash and random entries matched by pair, hour and exposure. Resample whole weeks jointly across pairs.

**O** Target 1,100 closes across ≥90 active days. Scaling the old interval gives 601 × (13.25/10)² ≈ 1,055 for ±10 basis points assuming similar dependence and volatility. Recheck feasibility before freezing. Sparse results stay inconclusive.

**O** Match every signal by ID. Keep the existing 10+1 basis point assumption per side for historical bars only.

- **Estimado** — frozen development average net return at entry.
- **Simulado** — use the first snapshot received ≥300 ms after each decision. Consume displayed asks to buy and bids to sell. Charge 10 basis points each way. Count partials, rejects and gaps. Never invent deeper liquidity. Stress with five seconds and two extra basis points per side.
- **Real** — “Sem ordens reais”. Only quotes and API times are observed. **S** [Spot Testnet](https://developers.binance.com/docs/binance-spot-api-docs/testnet/general-info) uses virtual funds. **O** Reserve it for integration checks.

**O** **End the project if the lower 95% bound on stressed mean net return is ≤0** or sample falls short. Failure to establish an edge suffices. Money stays locked regardless.

## 6. Controls

**O** “Teste fixo” shows locked settings. Example 1,000 USDT initial, 100 per entry, all hours, no price stop or target, 20 USDT daily equity loss pauses entries until midnight Brasília. “Criar cópia” allows pairs, amount, hours, stop, target and stricter limits in a separate experiment. Skip aggressiveness sliders. Lock freshness checks, costs and real funds.

## 7. Several robots

**M** [Trades](book-trades.png) repeats unmeasured values. [Proof](follow-proof.png) mixes run selection with monitoring. [Controls](controls.png) warns about mismatched service paths. [Configuration](config-normal.png) exposes filenames.

**O** Replace the sidebar and large candle chart with this 1280 × 750 overview.

```text
Robôs   Operações   Comparar   Configurar   Saúde      [USDT | BNB]
DINHEIRO FICTÍCIO · Real bloqueado              [Pausar todas as compras]
Robô           Estado       Hoje   Saldo    Abertas   Dados     Ação
Day trade      Aguardando     0    1.000       0      1 s       [Pausar]
Moedas novas   Pausado        —       —        0      —         [Ligar]
Day trade · Teste fixo · Esperando confirmação dos compradores
Perda diária 0 de 20 USDT                   0 de 1.100 operações
Posições abertas | Encerradas | Sinais ignorados
```

**O** Persist each switch. Pause stops entries and manages exits until flat. Show confirmed state. Disable mismatched service actions. Put runs inside each robot. Separate wallets, one display currency. Reset only when flat, confirm initial balance and archive history. Manual intervention marks the test interrupted. Compare same dates by net %, exposure and peak-to-trough loss.

## 8. Trade table

**O** Full width, 12 columns, 1,000 points before spacing.

```text
Data/hora Par Duração Compra Venda Valor Taxas Previsto Líquido % API(ms) Saída
106       89  75      85     85    79    69    85       85      72 76      94
```

**O** Label API as ping. Keep the [detail chart](book-trade-details.png). Replace token taxes with quantity, fill timeline, spread, price impact, prediction error and exit reason. Track net per trade with interval, fees/gross winning gains, average win/loss, longest losing streak and unfilled share.

## 9. First fortnight

**O**

- Days 1–2 · Start capture. Stop on gaps or clock drift.
- Days 3–5 · Replay existing bars month by month. Stop if gross ≤22 basis points or projected sample falls short.
- Days 6–8 · Replay delayed quotes. Stop if costs erase gains. Freeze before January or defer the entire test by one month.
- Days 9–14 · Check feed integrity and replay December again. Hide validation profits. Stop on replay discrepancies. Two weeks can reject, never certify.

**O · Most certain** — Retire old signal. Keep CPU. Separate paper wallets.

**O · Least certain** — Rebound persistence and sample size.

**Only you can answer** — Se o teste não mostrar lucro, o simulador sozinho ainda vale seu tempo?
