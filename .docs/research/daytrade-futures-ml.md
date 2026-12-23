# Day-trade trained robot: 30 futures, 8 h, fixed on 2026-12-23 before training

Continues the day-trade line after the review of all tests (`.docs/research/daytrade-decisions.md`,
"Review of 2026-12-23"). This is the one test promised in `robots-protocol.md` ("one trained model on
hourly inputs with every signal plus funding and open interest") that was never written or run at
30-coin scale. Nothing about this model's predictions or results has been looked at before this file.

Goal: a day-trade robot that learns from history and is not overfitted to it. One model, one fixed
set of features and parameters, walk-forward training with a label embargo, a written pass mark, and a
sealed period opened only if the development test passes.

## Data and universe

- Source: `~/.local/share/cryptobot-datasets/binance-um-30-dev` (5-minute USD-M futures candles and
  daily metrics files) and `binance-um-1d-dev` (daily futures candles and fundingRate zips).
- Period: 2022-01-01 00:00 UTC to 2023-12-31 24:00 UTC. December 2021 is used only to warm up
  features. 2024-01-01 to 2025-05-31 stays sealed and is not downloaded or opened unless this
  protocol passes development and is frozen. Nothing after 2023-12-31 is used.
- Universe: every UTC month, the 30 USDT perpetuals with the highest median daily quote volume of
  the previous month, at least 90 days of daily candles, excluding BTC, ETH, SOL and XRP and the
  index products used by `research/robots.py` (`r.universe(seg, sorted(ranking.INDEXES | set(r.ORIGINAL)))`).
  Dead contracts stay in the universe for the month they stop trading.
- Cost tier per month: inside that month's 30 coins, rank 1 to 15 by the previous month's median
  daily quote volume pay 8 bps per side; ranks 16 to 30 pay 11 bps per side. Real funding is paid or
  received at each settlement while the position is open.
- Missing candles: features forward-fill a gap of at most 12 bars (1 hour). No entry and no training
  row when entry or exit open is missing. An open position with a missing exit price is closed at
  the last known close, 1% against the position.

## Decisions, features and label

- Decision every UTC hour on the closed 5-minute bar ending at the hour boundary. Features use only
  bars up to that close. Open interest, long/short ratios and taker long/short ratio are used one
  full 5-minute bar late (shifted by one bar after forward-filling gaps up to 12 bars). Funding is
  the last settled rate and the sum of rates of the previous 7 days, only settlements before the
  decision bar.
- Entry: open of the next 5-minute bar (the bar starting at the hour boundary). Exit: open 8 hours
  (96 bars) later. No stop, no target.
- Target for training: log return from entry open to exit open minus the equal-weight mean of that
  return across the universe coins at the same decision hour. Training rows need a finite label.
- Features (all computed at the decision bar):
  - returns: log close returns over 1, 3, 6, 12, 36, 96, 288 and 2016 bars (5 min to 7 days);
  - volatility: root mean square of 1-bar returns over 12, 96 and 288 bars, and 12/288;
  - range: high-low over close for 12 and 96 bars; close position in that range for 12 and 96;
  - volume and trades: quote volume and trade count over 12 and 96 bars divided by the previous
    288-bar average per bar; taker-buy quote share over 12 and 96 bars, its 12 minus 96 difference;
  - open interest: log change over 6, 12, 96 and 288 bars; log(open interest / its 288-bar mean);
  - funding: last rate, trailing 7-day sum;
  - long/short: top-trader and all-account long/short ratios (level, 96-bar log change), taker
    long/short ratio (last, 96-bar mean);
  - market: equal-weight universe mean return over 12, 96 and 288 bars; the coin's return minus
    that mean for 12, 96 and 288; share of universe coins with positive 96 and 288-bar return;
    mean universe 288-bar volatility; across the universe at that hour, the percentile rank (0 to
    1) of ret_12, ret_96, ret_288, vol_96, volume_ratio_96, taker_share_96, oi_change_96,
    oi_change_288, funding_last, ls_all, ls_top and taker_ls;
  - time: sine and cosine of the UTC hour, and weekday number.
  60 features. No symbol identifier.

## Model and walk-forward

- One LightGBM regressor, L2 objective: `num_leaves=15`, `learning_rate=0.02`, `n_estimators=100`,
  `min_child_samples=2000`, `subsample=1.0`, `colsample_bytree=1.0`, `reg_lambda=0.0`, `seed=7`,
  `num_threads=6`, deterministic. No tuning; these are the values of the previous 4-coin test.
- Trained on every hourly decision row in the universe from 2022-01-01 to the day before the
  predicted quarter starts, with the added rule that a row is dropped when its 8-hour label ends
  after the quarter start (label embargo: no overlapping future information).
- Retrained at each quarter start. Predicted quarters (out of sample): 2022-07-01 to 2022-09-30,
  2022-10-01 to 2022-12-31, and the four quarters of 2023. Predictions are made only with the model
  trained before each quarter. No other feature set, model, horizon or parameter is tried.

## Trading rule (one look)

- Decision slots at 00:00, 08:00 and 16:00 UTC only (three non-overlapping 8-hour slots per day).
- In each slot, long the 3 universe coins with the highest predicted relative return and short the
  3 with the lowest predicted relative return. Equal notional on every leg (gross 100% of the
  slot: 0.5 long and 0.5 short). Fewer than 6 eligible coins: no trade in that slot.
- Entry at the open of the slot bar; exit 8 hours later at the open (or forced exit above).
- Net trade return: side x (exit/entry - 1) - 2 x cost per side - side x sum of funding rates
  settled strictly after entry and at or before exit. Every trade reports gross and net in bps.
  Slot return is the mean of its 6 trade returns.

## Metrics, controls and pass mark

Developed on 2022-07-01 to 2023-12-31 (18 months, 6 predicted quarters). The bootstrap resamples
whole UTC weeks (Monday 00:00), all coins and slots together, 10,000 draws, seed 7. Intervals are
97.5% (two-sided 95%).

Reported for information: mean gross and net bps per trade and per slot; both legs and long/short;
rank correlation between prediction and realized relative return in every quarter and in both
halves; decile spread of relative return; each quarter's net; best and worst 1% trimmed; stress at
15 bps per side; random control (for each slot, same number of random long and short universe coins,
1,000 draws, same costs); worst drawdown of the compounded slot equity; number of trades.

A pass on development requires all of:

1. at least 2,000 trades (about 9,800 expected) and at least 60 predicted weeks;
2. 97.5% weekly block interval of mean net return per trade above zero;
3. positive mean net in 2022-H2 (July to December) and in 2023;
4. positive trimmed mean after removing the best 1% and after removing the worst 1% of trades;
5. lower 97.5% bound above zero with all costs at 15 bps per side;
6. mean net above the 97.5th percentile of the 1,000 random-control means;
7. worst drawdown of the compounded slot equity under 40%.

If development fails, the day-trade robot stays off and no second version is tried on these years.

## Confirmation only if development passes

Freeze this document, code and the final model configuration; then download 2024-01-01 to
2025-05-31 (the sealed period) once. Rebuild the monthly 30-coin universe and features with the same
definitions, train one model on all 2022-2023 development rows whose labels end by 2024-01-01, and
predict 2024-01-01 to 2025-05-31 with the same trading rule and pass mark (replacing the 18-month
halves by the two calendar halves of the sealed period). One opening only. If it fails, the sealed
period is closed again and the day-trade robot stays off. A pass goes to paper as "in test", never
to real money directly.
