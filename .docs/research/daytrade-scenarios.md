# Day-trade model for BTC, ETH, SOL, XRP: scenario test

Offline research only (`research/daytrade.py`). No bot integration and no orders.

## Verdict

**No edge. Nothing survives 10 bps per side, and nothing survives zero cost either.** Do not
wire this model into the bot, not even in paper mode as a trading signal.

| Test period, frozen 60-minute model | trades | net bps/trade | 95% interval | win rate | total return | buy and hold |
|---|---|---|---|---|---|---|
| 2026-11 | 263 | -23.5 | [-42.5, -1.9] | 39.2% | -15.48% | -24.68% |
| 2026-12 (1-20) | 338 | -32.5 | [-48.7, -14.6] | 37.3% | -27.45% | -16.44% |
| pooled | 601 | -28.6 | [-41.0, -14.5] | 38.1% | -42.93% | - |

- **Gross of all costs** the trades made -6.6 bps [-19.0, +7.5]; the average minute in the same
  periods made about -3.5 bps over 60 minutes, so the entries were no better than random.
- **No ranking skill:** rank correlation between prediction and outcome was -0.0005 in November
  and -0.045 in December.
- **The walk-forward months did not show an edge either:** the chosen configuration netted
  -4.9 bps per trade. The 7 of 36 configurations with a positive net all had fewer than 100
  trades and intervals crossing zero. The chosen one's +17 bps gross came in mostly rising
  months (buy and hold +32%, +9%, -15%) and did not repeat on the test months.
- **It buys falls:** in the crash windows it was in a position 57% of the time (12.5% overall)
  and lost 187 bps per trade. The 12 trades around the 2026-12-04 crash lost about
  6.7% of capital.
- **The only positive rows are not evidence:** up days (+6.8) and spike windows (+96.1) have
  intervals that cross zero, and both labels are known only after the fact.
- **Delay and slippage do not matter** (1 to 5 s: -28.2 to -28.7 bps); the signal is what is
  missing.

## Protocol (fixed on 2026-12-21, before any November or December result)

Before this section was written, December data was inspected only for row counts, schema and
sample rows. No return, price path or model output for November or December had been computed.

### Data

| Range | Source | Use |
|---|---|---|
| 2025-06 to 2026-05 | 1m monthly archive zips in the collector's `raw/` (read-only) | training |
| 2026-06 to 2026-10 | 1s CSVs in `binance-1s/`, aggregated to 1m | training, walk-forward |
| 2026-11 | 1s CSVs, aggregated to 1m | test 1, frozen model |
| 2026-12-01 to 12-20 | 1s daily archive zips in the collector's `raw/` | test 2, same frozen model |

The December parquet tables have no taker-buy columns, so December is read from the raw archive
zips, which keep every Binance column.

### Decisions, execution and costs

- A decision is taken at every minute boundary from closed 1m bars only. Entry is the open of
  the 1s bar that starts at that boundary; exit is the same open `h` minutes later.
- Amendment before any test result: a second without trades repeats the previous close, so the
  fill is the first traded price at or after that second. With this rule the 1m bars built from
  1s rows match Binance's 1m bars for June 2026.
- Horizons `h`: 5, 15 and 60 minutes.
- Spot, long or flat, one position per symbol, no new entry until the exit. Each symbol is one
  quarter of the capital.
- **Cost assumption** (not measured): 10 bps taker fee plus 1 bp half spread and slippage per
  side. Net return of a trade: `exit * (1 - c) / (entry * (1 + c)) - 1`, `c` = fee + slippage.
  Fee levels 0, 2, 5, 7.5 and 10 bps are reported, each with the 1 bp slippage, plus gross.
- Break-even cost per side: `G / (2 + G)`, `G` = mean gross trade return.

### Model and selection

- One LightGBM regressor for the four symbols, target = return from entry open to exit open.
- Features: returns, realised volatility, range, relative volume and trade count, taker-buy
  imbalance, BTC returns and imbalance, return relative to BTC, hour, weekday, symbol.
- Training rows every 5th minute. Walk-forward validation months 2026-08, 09 and 10, expanding
  training window, embargo of 60 minutes (the longest horizon) after the label ends.
- Grid: horizon {5, 15, 60} x leaves {15, 63} x trees {100, 300} x entry quantile
  {0.98, 0.995, 0.999}. Fixed: learning rate 0.02, min 2000 rows per leaf, seed 7.
- Entry rule: prediction above zero and above the entry quantile of the training predictions.
- Selection: highest mean net return per trade over the three validation months at base cost,
  among configurations with at least 100 trades on at least 20 days.
- Final model: the chosen configuration trained on all data up to 2026-10-31. Its threshold,
  and the baseline thresholds, come from that training data only.

### Baselines

- Flat: zero.
- Buy and hold: equal weight, one entry and one exit per period, with costs.
- Momentum: enter when the trailing `h`-minute return is above its training quantile `q`.
- Mean reversion: enter when it is below its training quantile `1 - q`.

Momentum and mean reversion use the model's chosen `h` and `q`, and the same execution and costs.

### Scenarios (November and December only)

| Scenario | Definition |
|---|---|
| Up, flat, down day | symbol's UTC day return above +1%, within ±1%, below -1% |
| High, low volatility | symbol's daily realised volatility above or not above its training-period median |
| Crash, spike | per symbol, the 5 largest 60-minute falls and rises, at least 24 h apart; trades entered from 60 minutes before the window starts to 60 minutes after it ends |
| Sessions | entry hour UTC: Asia 00-08, Europe 08-13, US 13-21, late 21-24 |
| Weekday, weekend | UTC day of the entry |
| Symbol, cost level | as named |
| Stress | entry and exit 1 to 5 seconds late; slippage doubled to 2 bps |

Day-type and crash labels are known only after the fact: they describe behaviour, they are not
filters a live bot could use.

Each row reports trades, net bps per trade, 95% bootstrap interval over UTC days (10,000
resamples), win rate, maximum drawdown of the summed trade returns, and exposure (share of
available symbol-minutes in a position). A row with fewer than 30 trades or 5 trading days is
`insufficient data`.

### Verdict rule

An edge **survives 10 bps per side** only if the mean net return per trade is above zero in both
November and December, the lower bound of the pooled 95% interval is above zero, and it beats
the three baselines. With fewer than 100 pooled trades or 20 trading days the verdict is
`insufficient data`. Otherwise it is `no edge`.

## Limits

- **Two test months, both falling hard.** A long-only model was never tested on a rising month
  outside the data used to choose it.
- **Costs are assumed, not measured:** no order book, market impact, partial fills or
  rejections.
- **Bar data only:** no order book, funding or open interest.
- **Narrow search:** one model family, a small grid, fixed-time exit with no stop and no
  take-profit. The chosen horizon is the longest allowed one.
- **Intervals resample days** as independent; they do not cover the risk of a different regime.
- **Drawdowns** are over summed (not compounded) trade returns.
- **One change after a first walk-forward run:** the fill rule for seconds without trades. It
  was made before any test result and chose the same configuration.

## Reproduce

```bash
cd research
uv run ruff check . && uv run pytest
OMP_NUM_THREADS=6 uv run python daytrade.py select   # about 3 minutes, peak 2.9 GB
OMP_NUM_THREADS=6 uv run python daytrade.py test     # about 15 seconds
```

The scripts write to `research/artifacts/daytrade/` (model, `frozen.json`, `select.md`,
`test.md`, and `select-scenarios.md`, the same scenario tables on the validation months) and
cache 1m arrays in `.tmp/daytrade/`. A second run with seed 7 from an empty cache produced
byte-identical files.

## Results

### Test periods, frozen model

| 2026-11 | n | net bps/trade | 95% interval | win rate | max DD | exposure | total return |
|---|---|---|---|---|---|---|---|
| flat | 0 | +0.0 | - | - | 0.00% | 0.00% | +0.00% |
| buy and hold | 4 | -2467.6 | - | 0% | 34.29% | 100.00% | -24.68% |
| momentum | 203 | -20.0 | [-44.4, +0.9] | 34.0% | 12.63% | 7.05% | -10.13% |
| reversion | 227 | -33.6 | [-52.3, -12.4] | 40.1% | 20.01% | 7.88% | -19.07% |
| model | 263 | -23.5 | [-42.5, -1.9] | 39.2% | 18.14% | 9.13% | -15.48% |

Rank correlation of prediction and 60m return: -0.0005. Mean 60m gross return of all decision minutes: -3.66 bps.

| 2026-12 (1-20) | n | net bps/trade | 95% interval | win rate | max DD | exposure | total return |
|---|---|---|---|---|---|---|---|
| flat | 0 | +0.0 | - | - | 0.00% | 0.00% | +0.00% |
| buy and hold | 4 | -1643.8 | - | 0% | 28.74% | 100.00% | -16.44% |
| momentum | 239 | -37.3 | [-59.4, -19.5] | 33.9% | 24.31% | 12.45% | -22.30% |
| reversion | 263 | -38.2 | [-59.5, -8.4] | 35.7% | 25.66% | 13.70% | -25.12% |
| model | 338 | -32.5 | [-48.7, -14.6] | 37.3% | 28.13% | 17.60% | -27.45% |

Rank correlation of prediction and 60m return: -0.0447. Mean 60m gross return of all decision minutes: -3.30 bps.

### Pooled November + December, frozen model

#### Scenarios (base cost: 10 + 1 bps per side)

| scenario | n | net bps/trade | 95% interval | win rate | max DD | exposure | momentum bps (n) | reversion bps (n) |
|---|---|---|---|---|---|---|---|---|
| all | 601 | -28.6 | [-41.0, -14.5] | 38.1% | 45.77% | 12.52% | -29.4 (442) | -36.1 (490) |
| up day | 188 | +6.8 | [-10.5, +26.9] | 43.6% | 5.40% | 15.99% | -4.8 (196) | -5.3 (99) |
| flat day | 115 | -28.0 | [-42.4, -16.1] | 32.2% | 8.14% | 6.94% | -30.3 (83) | -11.9 (75) |
| down day | 298 | -51.1 | [-63.0, -37.3] | 36.9% | 38.28% | 15.14% | -58.4 (163) | -51.5 (316) |
| high volatility | 575 | -28.5 | [-41.3, -13.8] | 38.8% | 43.87% | 14.61% | -28.9 (426) | -37.4 (479) |
| low volatility | 26 | -31.2 | insufficient data | 23.1% | 2.18% | 3.01% | -41.5 (16) | +19.9 (11) |
| crash windows | 34 | -186.6 | [-215.3, -132.5] | 14.7% | 15.87% | 56.67% | -170.2 (10) | -188.3 (40) |
| spike windows | 33 | +96.1 | [-54.2, +230.5] | 54.5% | 3.71% | 55.00% | +60.9 (39) | -0.7 (17) |
| Asia 00-08 UTC | 166 | -5.0 | [-25.8, +15.5] | 43.4% | 5.97% | 10.38% | -13.7 (130) | -19.8 (123) |
| Europe 08-13 UTC | 109 | -52.6 | [-96.2, -2.9] | 33.0% | 15.78% | 10.90% | -57.7 (81) | -47.3 (66) |
| US 13-21 UTC | 255 | -28.8 | [-51.0, -5.2] | 36.1% | 20.91% | 15.94% | -24.8 (182) | -36.9 (223) |
| late 21-24 UTC | 71 | -45.9 | [-108.3, +12.3] | 40.8% | 8.96% | 11.83% | -40.8 (49) | -49.8 (78) |
| weekday | 394 | -31.5 | [-46.6, -14.8] | 37.8% | 34.54% | 11.73% | -30.7 (294) | -39.0 (351) |
| weekend | 207 | -22.9 | [-45.5, +6.2] | 38.6% | 12.06% | 14.37% | -26.8 (148) | -28.8 (139) |
| BTCUSDT | 134 | -29.6 | [-46.9, -8.8] | 37.3% | 45.49% | 11.17% | -34.2 (95) | -38.9 (109) |
| ETHUSDT | 150 | -25.7 | [-41.1, -8.7] | 42.0% | 44.40% | 12.50% | -23.0 (113) | -38.1 (120) |
| SOLUSDT | 166 | -34.4 | [-48.5, -18.8] | 35.5% | 60.76% | 13.83% | -20.3 (124) | -30.3 (137) |
| XRPUSDT | 151 | -24.1 | [-42.4, -5.1] | 37.7% | 37.76% | 12.58% | -41.8 (110) | -38.1 (124) |

#### Cost per side (bps)

| cost | n | net bps/trade | 95% interval | win rate | max DD | exposure |
|---|---|---|---|---|---|---|
| gross | 601 | -6.6 | [-19.0, +7.5] | 45.9% | 21.32% | 12.52% |
| fee 0 + slippage 1 | 601 | -8.6 | [-21.0, +5.5] | 45.1% | 23.22% | 12.52% |
| fee 2 + slippage 1 | 601 | -12.6 | [-25.0, +1.5] | 43.3% | 27.02% | 12.52% |
| fee 5 + slippage 1 | 601 | -18.6 | [-31.0, -4.5] | 41.6% | 32.71% | 12.52% |
| fee 7.5 + slippage 1 | 601 | -23.6 | [-36.0, -9.5] | 40.3% | 38.45% | 12.52% |
| fee 10 + slippage 1 | 601 | -28.6 | [-41.0, -14.5] | 38.1% | 45.77% | 12.52% |

Break-even total cost per side: **-3.31 bps** (fee -4.31 bps after 1 bp slippage). A negative value means the trades lose even at zero cost.

#### Stress

| case | n | net bps/trade | 95% interval | win rate | max DD | exposure |
|---|---|---|---|---|---|---|
| no delay | 601 | -28.6 | [-41.0, -14.5] | 38.1% | 45.77% | 12.52% |
| 1 s late | 601 | -28.6 | [-41.0, -14.5] | 38.1% | 45.69% | 12.52% |
| 2 s late | 601 | -28.5 | [-40.9, -14.6] | 37.8% | 45.62% | 12.52% |
| 3 s late | 601 | -28.7 | [-41.1, -14.8] | 37.1% | 45.97% | 12.52% |
| 4 s late | 601 | -28.4 | [-40.9, -14.4] | 37.4% | 45.60% | 12.52% |
| 5 s late | 601 | -28.2 | [-40.6, -14.3] | 38.3% | 45.28% | 12.52% |
| slippage doubled | 601 | -30.6 | [-43.0, -16.5] | 37.1% | 48.70% | 12.52% |

#### Crash and spike windows

| kind | symbol | start (UTC) | 60m move | model trades | sum of net bps |
|---|---|---|---|---|---|
| crash | BTCUSDT | 12-04 22:09 | -11.82% | 3 | -656 |
| crash | BTCUSDT | 12-03 08:54 | -6.30% | 2 | -464 |
| crash | BTCUSDT | 11-21 03:08 | -4.63% | 2 | -362 |
| crash | BTCUSDT | 11-27 14:06 | -4.18% | 0 | - |
| crash | BTCUSDT | 11-05 14:27 | -3.90% | 1 | +92 |
| crash | ETHUSDT | 12-04 22:08 | -11.73% | 3 | -601 |
| crash | ETHUSDT | 11-20 15:04 | -6.07% | 2 | -479 |
| crash | ETHUSDT | 11-08 21:07 | -5.29% | 1 | -270 |
| crash | ETHUSDT | 11-27 14:06 | -5.07% | 0 | - |
| crash | ETHUSDT | 11-05 14:54 | -4.85% | 2 | -332 |
| crash | SOLUSDT | 12-04 22:10 | -12.77% | 3 | -755 |
| crash | SOLUSDT | 11-05 14:25 | -5.00% | 2 | -353 |
| crash | SOLUSDT | 12-03 05:10 | -4.58% | 2 | -474 |
| crash | SOLUSDT | 11-20 14:48 | -4.20% | 1 | -120 |
| crash | SOLUSDT | 11-27 14:06 | -4.04% | 1 | +20 |
| crash | XRPUSDT | 12-04 22:10 | -14.23% | 3 | -682 |
| crash | XRPUSDT | 11-20 14:25 | -4.26% | 1 | -105 |
| crash | XRPUSDT | 11-08 20:56 | -4.23% | 1 | -124 |
| crash | XRPUSDT | 12-03 17:22 | -3.98% | 2 | -346 |
| crash | XRPUSDT | 11-05 14:25 | -3.94% | 2 | -335 |
| spike | BTCUSDT | 11-21 06:17 | +5.24% | 2 | +337 |
| spike | BTCUSDT | 11-23 13:27 | +5.20% | 1 | +87 |
| spike | BTCUSDT | 12-05 13:11 | +5.01% | 1 | +171 |
| spike | BTCUSDT | 11-15 02:02 | +4.58% | 2 | +307 |
| spike | BTCUSDT | 12-03 15:04 | +4.34% | 0 | - |
| spike | ETHUSDT | 11-23 13:27 | +6.75% | 2 | +7 |
| spike | ETHUSDT | 12-05 16:39 | +6.45% | 3 | +158 |
| spike | ETHUSDT | 11-15 02:02 | +5.76% | 1 | +505 |
| spike | ETHUSDT | 11-21 05:51 | +5.65% | 1 | +478 |
| spike | ETHUSDT | 11-04 14:18 | +5.36% | 2 | +321 |
| spike | SOLUSDT | 11-23 13:27 | +7.92% | 2 | +213 |
| spike | SOLUSDT | 12-04 23:10 | +6.74% | 3 | -784 |
| spike | SOLUSDT | 11-15 02:02 | +6.34% | 1 | +516 |
| spike | SOLUSDT | 11-04 14:06 | +5.39% | 1 | +315 |
| spike | SOLUSDT | 12-03 13:40 | +4.92% | 1 | +429 |
| spike | XRPUSDT | 12-04 23:10 | +9.22% | 3 | -699 |
| spike | XRPUSDT | 11-23 13:27 | +8.63% | 2 | +317 |
| spike | XRPUSDT | 11-15 02:02 | +6.31% | 2 | +422 |
| spike | XRPUSDT | 12-06 12:09 | +4.52% | 2 | -80 |
| spike | XRPUSDT | 11-04 14:14 | +4.46% | 1 | +150 |

**Verdict by the fixed rule: no edge**

### Walk-forward selection (2026-08 to 2026-10, used to choose: not a test)

| h | leaves | trees | q | n | gross bps | net bps | 95% interval | net by month |
|---|---|---|---|---|---|---|---|---|
| 5 | 15 | 100 | 0.98 | 2996 | +3.2 | -18.8 | [-20.7, -16.9] | -17.7 / -18.2 / -21.8 |
| 5 | 15 | 100 | 0.995 | 760 | +4.7 | -17.3 | [-20.6, -13.5] | -18.9 / -13.3 / -19.4 |
| 5 | 15 | 100 | 0.999 | 121 | -4.8 | -26.7 | [-42.8, -8.0] | -42.9 / -7.3 / -15.6 |
| 5 | 15 | 300 | 0.98 | 3254 | +2.7 | -19.3 | [-20.7, -17.9] | -18.0 / -18.6 / -22.8 |
| 5 | 15 | 300 | 0.995 | 830 | +1.8 | -20.1 | [-24.2, -15.8] | -22.1 / -17.6 / -19.1 |
| 5 | 15 | 300 | 0.999 | 106 | -3.4 | -25.4 | [-44.9, -1.7] | -39.8 / -10.4 / -12.8 |
| 5 | 63 | 100 | 0.98 | 3497 | +2.6 | -19.3 | [-20.9, -17.8] | -18.4 / -18.7 / -22.3 |
| 5 | 63 | 100 | 0.995 | 865 | +2.5 | -19.5 | [-23.1, -15.2] | -21.4 / -16.7 / -19.2 |
| 5 | 63 | 100 | 0.999 | 125 | -4.1 | -26.1 | [-40.5, -7.4] | -46.4 / -4.6 / -9.8 |
| 5 | 63 | 300 | 0.98 | 3739 | +1.7 | -20.3 | [-21.4, -19.1] | -19.3 / -20.3 / -21.9 |
| 5 | 63 | 300 | 0.995 | 881 | +1.0 | -21.0 | [-25.7, -16.1] | -24.3 / -17.5 / -18.4 |
| 5 | 63 | 300 | 0.999 | 110 | -5.1 | -27.0 | [-47.8, -2.1] | -49.6 / -7.3 / -10.1 |
| 15 | 15 | 100 | 0.98 | 1399 | +4.6 | -17.4 | [-22.2, -13.0] | -10.7 / -18.0 / -27.2 |
| 15 | 15 | 100 | 0.995 | 336 | +3.6 | -18.4 | [-26.8, -9.0] | -18.2 / -20.5 / -15.5 |
| 15 | 15 | 100 | 0.999 | 55 | +28.3 | +6.3 | [-15.6, +21.8] | +15.9 / -11.4 / -1.8 |
| 15 | 15 | 300 | 0.98 | 1525 | +4.8 | -17.2 | [-21.2, -13.5] | -13.5 / -17.8 / -22.2 |
| 15 | 15 | 300 | 0.995 | 384 | +2.5 | -19.5 | [-28.8, -8.6] | -18.2 / -19.0 / -23.7 |
| 15 | 15 | 300 | 0.999 | 51 | +30.8 | +8.8 | [-13.8, +24.4] | +24.2 / -18.4 / -3.3 |
| 15 | 63 | 100 | 0.98 | 1543 | +4.6 | -17.4 | [-21.2, -13.9] | -14.7 / -18.4 / -20.8 |
| 15 | 63 | 100 | 0.995 | 329 | +5.9 | -16.1 | [-27.1, -7.2] | -9.7 / -22.9 / -22.3 |
| 15 | 63 | 100 | 0.999 | 49 | +29.0 | +7.0 | [-21.9, +23.5] | +7.0 / +22.4 / -19.2 |
| 15 | 63 | 300 | 0.98 | 1638 | +4.8 | -17.2 | [-21.3, -13.4] | -14.5 / -18.7 / -19.5 |
| 15 | 63 | 300 | 0.995 | 375 | +9.7 | -12.3 | [-21.0, -3.7] | -7.4 / -14.8 / -21.3 |
| 15 | 63 | 300 | 0.999 | 53 | +25.3 | +3.3 | [-18.2, +15.6] | +5.1 / -2.0 / +3.9 |
| 60 **chosen** | 15 | 100 | 0.98 | 332 | +17.1 | -4.9 | [-19.8, +10.0] | -3.1 / -13.6 / +9.5 |
| 60 | 15 | 100 | 0.995 | 42 | +44.6 | +22.5 | [-31.0, +75.8] | +88.0 / -40.7 / +62.8 |
| 60 | 15 | 100 | 0.999 | 3 | -13.1 | -35.1 | [-120.9, +7.8] | - / -120.9 / +7.8 |
| 60 | 15 | 300 | 0.98 | 399 | +16.1 | -5.9 | [-18.8, +7.1] | -6.8 / -6.3 / -3.2 |
| 60 | 15 | 300 | 0.995 | 67 | +32.2 | +10.2 | [-21.9, +35.5] | +32.8 / -32.0 / +35.8 |
| 60 | 15 | 300 | 0.999 | 3 | -13.1 | -35.1 | [-120.9, +7.8] | - / -120.9 / +7.8 |
| 60 | 63 | 100 | 0.98 | 292 | +15.4 | -6.6 | [-22.1, +9.3] | +6.5 / -22.9 / +6.1 |
| 60 | 63 | 100 | 0.995 | 53 | +27.4 | +5.3 | [-42.8, +55.5] | +51.9 / -30.1 / -10.3 |
| 60 | 63 | 100 | 0.999 | 2 | -21.8 | -43.7 | [-120.9, +33.5] | - / -120.9 / +33.5 |
| 60 | 63 | 300 | 0.98 | 376 | +5.8 | -16.2 | [-28.0, -4.7] | -15.3 / -26.0 / -2.0 |
| 60 | 63 | 300 | 0.995 | 82 | +17.9 | -4.1 | [-36.5, +18.9] | +23.7 / -35.7 / -9.3 |
| 60 | 63 | 300 | 0.999 | 3 | -13.1 | -35.1 | [-120.9, +7.8] | - / -120.9 / +7.8 |

Configurations with positive net: 7 of 36.

Frozen: h=60 min, leaves=15, trees=100, q=0.98, threshold=6.42 bps predicted, training rows=595488, model sha256 `1b92136f90736256`.
