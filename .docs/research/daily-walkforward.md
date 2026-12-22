# Each past day as if it were new

## Protocol (fixed on 2026-12-22, before any result of this battery)

- **Days**: 2026-12-01 to 2026-12-21, each one replayed alone from 00:00 UTC. The first eight days of
  the sample are only used for training.
- **Model of a day**: `train_gbt.py` recipe unchanged, seed 7. Trained on every earlier day up to two
  days before; the day before is the calibration block. One embargo (31 min) at each boundary, so
  every label used had closed before the day began. Hyperparameters are chosen per day.
- **Trades**: `cryptobot replay` with the committed configuration, 0.01 BNB per buy. A pair counts for
  the day it was bought; the replay runs 40 minutes past midnight so positions can close. A position
  still open then counts as a total loss.
- **Delays**: 4 blocks (committed), 20, 40 (closest to our measured data delay, median 14.4 s) and 80.
- **Risk engine**: on, and off as a diagnostic. Before the collector fix of 2026-12-21 most
  tokens had no measured tax, so the engine refuses most past buys; off shows the model alone, with
  the simulator charging 10% per side when tax is unknown.
- **Also**: a model trained on labels computed with a 20-block delay, and buying every new pair.
- **Primary run**: 40 blocks, risk engine on.
- **Rule**: the primary run is positive if it has at least 30 buys over at least 5 days and the lower
  bound of its net per buy (95% bootstrap over days) is above zero. Otherwise it is not established.
  All other runs are secondary and cannot change that verdict.
- **Not a clean holdout**: these days were already seen in `newcoins-scenarios.md`, and the strategy's
  thresholds and exits were fixed knowing part of this period.

## Verdict: the primary run passes its rule, in simulation only

At 40 blocks with the risk engine on: 327 buys, +1.93 mBNB per 10 mBNB buy [+1.41, +2.57], win rate
0.71, +0.630 BNB in 21 days. 15 days up, 1 down, 5 without a trade. This does not change the
`not established` verdict of `newcoins-scenarios.md`: these are the same days, and no replay shows how
the token's operator reacts to a real buy.

- **Delay eats the gain.** Risk engine on: +3.10 at 4 blocks, +2.52 at 20, +1.93 at 40.
- **Only tokens with a measured tax work at 40 blocks.** Without the risk engine the same models lose
  0.52 mBNB per buy (13 of 21 days down). Part of that is the simulator charging 10% per side when
  tax is unknown, so the two groups are not directly comparable.
- **Few chances in this period.** The engine refused 4,181 buys for unknown or high tax and let 327
  through. The collector fix of 2026-12-21 should raise that share.
- **Training on 20-block labels** changes nothing with the engine on (+1.95) and turns the
  engine-off run from -0.52 to +0.24 [-0.04, +0.53], which is still inconclusive.
- **The 80-block runs are invalid as a delay test.** 80 blocks is 36 s and an order expires after 30 s,
  so no buy executed and each attempt only paid gas. They show that nothing trades past 30 s.
- **Not concentrated in a few trades**: the ten best of the primary run add 0.068 BNB. 172 of the 327
  buys fall on 2026-12-10 to 2026-12-13.
- **Not tested here**: extra slippage or a high real tax on top of the 40-block delay.

## Tables

| Run | n | Net per buy, mBNB [95% CI] | Total BNB | Win | Days up/down | Worst day |
|---|---|---|---|---|---|---|
| model lat4 risk | 327 | +3.10 [+2.61, +3.58] | +1.0131 | 0.91 | 16/0 | +0.0043 |
| model lat4 norisk | 4508 | +0.93 [+0.69, +1.19] | +4.1892 | 0.84 | 21/0 | +0.0002 |
| model lat20 risk | 327 | +2.52 [+2.13, +2.98] | +0.8233 | 0.84 | 16/0 | +0.0043 |
| model lat20 norisk | 4507 | +0.13 [-0.18, +0.43] | +0.5964 | 0.74 | 14/7 | -0.3528 |
| model lat40 risk | 327 | +1.93 [+1.41, +2.57] | +0.6300 | 0.71 | 15/1 | -0.0072 |
| model lat40 norisk | 4506 | -0.52 [-0.82, -0.21] | -2.3398 | 0.60 | 8/13 | -0.5217 |
| model lat80 risk | 327 | -0.30 [-0.30, -0.30] | -0.0981 | 0.00 | 0/16 | -0.0204 |
| model lat80 norisk | 4506 | -0.30 [-0.30, -0.30] | -1.3518 | 0.00 | 0/21 | -0.1029 |
| model-trained-lat20 lat40 risk | 324 | +1.95 [+1.03, +3.04] | +0.6331 | 0.71 | 15/1 | -0.0113 |
| model-trained-lat20 lat40 norisk | 3328 | +0.24 [-0.04, +0.53] | +0.7893 | 0.65 | 14/7 | -0.2190 |
| buy-every lat40 risk | 239 | -4.80 [-5.70, -4.08] | -1.1473 | 0.32 | 0/16 | -0.0975 |
| buy-every lat40 norisk | 29545 | -7.30 [-7.47, -7.15] | -215.8052 | 0.17 | 0/21 | -12.7135 |

| Day | model lat40 risk: n, win, net BNB | model lat40 norisk: n, win, net BNB | model lat4 norisk: n, win, net BNB | buy-every lat40 norisk: n, win, net BNB |
|---|---|---|---|---|
| 2026-12-01 | 17, 0.82, +0.0516 | 312, 0.57, -0.3579 | 313, 0.80, +0.1242 | 1508, 0.17, -10.9489 |
| 2026-12-02 | 23, 0.65, +0.0452 | 298, 0.56, -0.3196 | 298, 0.81, +0.1922 | 1583, 0.16, -11.5978 |
| 2026-12-03 | 15, 0.80, +0.0328 | 182, 0.59, -0.1407 | 182, 0.84, +0.1585 | 1184, 0.20, -8.1559 |
| 2026-12-04 | 0 | 166, 0.54, -0.1527 | 166, 0.83, +0.0927 | 1366, 0.18, -9.6507 |
| 2026-12-05 | 0 | 160, 0.57, -0.0916 | 160, 0.84, +0.1248 | 1308, 0.17, -9.5697 |
| 2026-12-06 | 6, 1.00, +0.0291 | 172, 0.66, +0.0645 | 172, 0.87, +0.2300 | 1343, 0.19, -9.5860 |
| 2026-12-07 | 0 | 167, 0.57, -0.1466 | 167, 0.87, +0.1964 | 1392, 0.17, -10.3032 |
| 2026-12-08 | 0 | 231, 0.56, -0.3494 | 231, 0.78, +0.0002 | 1429, 0.17, -10.8648 |
| 2026-12-09 | 14, 0.57, -0.0072 | 189, 0.54, -0.2777 | 189, 0.79, +0.0424 | 1271, 0.18, -9.0934 |
| 2026-12-10 | 68, 0.62, +0.0794 | 204, 0.61, +0.0304 | 204, 0.84, +0.2514 | 1486, 0.19, -10.0130 |
| 2026-12-11 | 30, 0.67, +0.0293 | 196, 0.59, -0.0956 | 196, 0.83, +0.1877 | 1616, 0.15, -11.4823 |
| 2026-12-12 | 33, 0.64, +0.0581 | 158, 0.68, +0.0695 | 158, 0.91, +0.3255 | 1295, 0.20, -9.0125 |
| 2026-12-13 | 41, 0.78, +0.1327 | 180, 0.68, +0.1047 | 180, 0.92, +0.3968 | 1235, 0.22, -8.1900 |
| 2026-12-14 | 6, 0.67, +0.0088 | 343, 0.52, -0.5217 | 343, 0.79, +0.0818 | 1692, 0.14, -12.7135 |
| 2026-12-15 | 21, 0.76, +0.0509 | 266, 0.67, +0.0504 | 266, 0.86, +0.3314 | 1283, 0.21, -8.7901 |
| 2026-12-16 | 1, 1.00, +0.0052 | 282, 0.60, -0.1442 | 283, 0.81, +0.1394 | 1640, 0.17, -12.1409 |
| 2026-12-17 | 28, 0.75, +0.0467 | 239, 0.63, -0.0742 | 239, 0.87, +0.3274 | 1606, 0.16, -12.0769 |
| 2026-12-18 | 8, 0.62, +0.0021 | 248, 0.60, -0.1505 | 248, 0.84, +0.2110 | 1327, 0.19, -9.7030 |
| 2026-12-19 | 4, 1.00, +0.0210 | 166, 0.59, +0.0258 | 166, 0.90, +0.2926 | 1293, 0.15, -10.0753 |
| 2026-12-20 | 0 | 206, 0.63, +0.1043 | 206, 0.89, +0.3609 | 1327, 0.15, -10.4551 |
| 2026-12-21 | 12, 0.92, +0.0443 | 141, 0.65, +0.0329 | 141, 0.83, +0.1222 | 1361, 0.12, -11.3823 |

## Reproduce

About 40 minutes with 8 processes. Needs the datasets and the frozen store copy of
`newcoins-scenarios.md` (git-ignored, `.tmp/newcoins/`).

```bash
cd research && uv run python daily_walkforward.py --dataset ../.tmp/newcoins/ds-default/2dc19c2f* \
  --dataset-lat20 ../.tmp/newcoins/ds-lat20/2481b51b* --data ../.tmp/newcoins/data \
  --bin ../target/release/cryptobot --config ../config --out ../.tmp/daily/out
```
