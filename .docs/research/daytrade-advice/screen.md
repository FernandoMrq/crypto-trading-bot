# Quick screen, fixed on 2026-12-23 before any result
Data: June 2025 to October 2026 only (17 months, development). November and December 2026 are not loaded.
Execution as in research/daytrade.py: entry and exit at bar opens, no overlap per symbol, 10+1 bps per side.
Percentiles use the previous 30 full days, refreshed daily. Taker share = taker quote / quote.
- H1 forced selling: 5m return below its 1st percentile, then the next minute closes up with taker share > 55%. Hold 90 (also 30, 240). BTC+ETH (Astra) and all four.
- H1x: the same shock without the confirmation.
- H2 squeeze: 60m range below its 10th percentile, then a close above that range's high with 5m taker share > 55%. Hold 60 (also 30, 120).
- H3 lead-lag: BTC 1m return above its 99.5th percentile and the alt moved less than half of it. Buy the alt. Hold 5 (also 1, 15).
- H4 US open: 60m return at 14:30 UTC below its 10th percentile for that time over the previous 60 days. Buy, hold 120 (also 60, 240).
- H5 slow trend: 7-day return above zero at 00:00 UTC, hold 1440 (also 4320, 10080). Not day trade; shows what a longer hold does to the fee.
Read as promising only if net > 0 with the 95% day interval above zero and gross above the same months' mean drift.
18 looks: about one false "promising" is expected by chance at the 5% level across both tails.
