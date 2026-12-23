# Futures screen, development period only, fixed on 2026-12-23 before any result
Data: Binance USD-M perpetuals BTC, ETH, SOL, XRP, 2022-01 to 2023-12. 2024-01 to 2025-05 stays sealed and is NOT downloaded.
Bars 5 min. Decision on closed bars; open interest and ratios used with one extra 5-min bar of delay. Entry and exit at bar opens. Both sides. No overlap per symbol and rule.
Cost: 5 bps taker + 1 bp slippage per side = 12 bps round trip, plus the real funding paid or received while held.
Percentiles over the previous 60 full days, refreshed daily. First 60 days are warm-up.
- F1 crowded side unwinds: 24 h open-interest change above its 80th percentile AND last funding rate above its 90th -> short; below its 10th -> long. Hold 8 h (also 4, 24).
- F1b: same, plus the last 1 h return already going against the crowded side.
- F2 rebound: 15-min return below -5 standard deviations (15-min sd of the previous day) AND open interest fell over 1% in the last 30 min -> long; mirrored up move with falling open interest -> short. Hold 1 h (also 4, 8).
- F3 trend: every 4 h, sign of the 24 h return when its size is above its 70th percentile, follow it. Hold 8 h (also 4, 24).
- F3b: F3 only when open interest rose over the same 24 h (new money).
- T trees: LightGBM on returns, volatility, open interest changes, funding, long/short ratios, taker share; target 8 h return. Train 2022, test 2023 with an 8 h gap; trade both sides past the training 2nd and 98th percentile of prediction. One configuration, the study's frozen one (15 leaves, 100 trees, rate 0.02).
Pass to the sealed test (Opus's rule): over 12 bps gross and net interval above zero by day resampling. 16 looks: one or so false pass is expected by chance.
