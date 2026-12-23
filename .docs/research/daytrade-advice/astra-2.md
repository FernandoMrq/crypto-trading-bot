# Astra · Round 2

**M** measured in the named files. **E** exploratory measurements from my in-memory replay of `fut_screen.py` on the four local 2022–23 Binance contracts. **O** opinion, including every proposed rule, forecast and threshold. One basis point (bp) is 0.01%.

## 1. Attack

- **Opus [O]** A 400-trade floor cannot protect against one market shock. **E** I reproduced F1’s 317 trades at +32.8 bp net. One SOL long on 10 November 2022 earned +7,437 bp including +1,543 funding under the screen’s accounting. That’s **71% of summed net gains** at equal stakes. Removing the best seven consecutive entry dates leaves +4.6 bp. Removing the best five trades leaves −16.4.
- **DeepSeek [O]** The best of several rules exceeding +5 bp after 300 trades could survive on noise. Even assuming the proposed 100 bp standard deviation and independent trades, one standard error is 5.8 bp. **E** F1’s 24-hour standard deviation was 743 bp.
- **My reversal is dead [O].** **M** `screen.txt` gives +2.4 gross against 22 cost on 1,751 trades. Without confirmation it earned +0.9 gross. I’d switch to paper futures for one final investigation.
- **M** `screen.md` counts 18 looks. The loop in `screen.py` runs 20 including two four-coin repeats. `fut_screen.py` resamples single entry days independently despite overlapping 24-hour positions across midnight. It also forward-fills up to 12 missing opens and sums funding rates without repricing the position. **O** Never simulate a fill on a copied price. Use settlement-time mark value for each funding payment.

## 2. Strategies still worth a test [O]

Use the 30 contracts and costs below. Free inputs from Binance public archives include five-minute candles, funding and mark prices, plus open interest for F1. Forecasts are bp per unit of total absolute entry value. **E** Proxies use BTC, ETH, SOL and XRP, 60 days of warm-up and screen accounting.

1. **Intraday crowd unwind.** Every five minutes, use open interest delayed one extra bar. Require its 24-hour log change above the previous 60 full UTC days’ 80th percentile. Short if last settled funding exceeds its 90th percentile, buy below its 10th, using the same history sampled every five minutes. Leveraged traders exiting under pressure may pay us. Wait one full bar after confirmation. Enter at the first eligible signal’s scheduled open before 16:00 UTC, skipping hours divisible by four at minute zero. Exit eight hours later. One position per coin. **E** 392 trades across 230 days, +24.5 price, +6.1 funding, −12 cost = +18.6 net, weekly interval [−22.6, +66.4]. Excluding 10–16 November 2022 entries gives **−9.1**. **O** Budget only 0–10 gross against 20. Kill on any gate below.
2. **Intraday relative strength.** Rank by trailing 24-hour return at midnight UTC. At 00:05 buy the strongest six and short the weakest six equally. Close everything at 08:05. Late buyers and sellers chasing news might pay. **E** One winner versus one loser on four coins yielded 665 complete baskets, +3.2 price, −0.6 funding, −12 cost. **O** Expect 0–5 gross against 20. Only a wider ranking merits one test. Kill on the same gates, counting baskets.

**O** A 24-hour hold crosses dates. Keep it as a diagnostic. Hedged funding needs 34 bp to cover both original round trips before basis risk. Leave listings to the other robot. Skip calendar searches, volatility bets without direction and maker fills without queue evidence.

## 3. What to train together [O]

Pool coins, train separate CPU models on 2022, purge one day, evaluate on 2023. Keep both observational.

1. **Risk first.** Regress next eight-hour log realized variance on trailing eight-hour and daily log variance using linear regression. **E** 8,722 nonoverlapping eight-hour blocks after screen gap filling, before feature lags. **O** Drop incomplete training windows. Require lower absolute log error than repeating yesterday’s same window and smaller drawdown at matched average exposure before considering sizing.
2. **Trade filter.** Ridge regression on funding percentile, open-interest percentile and recent volatility predicts signed net bp. **E** Only 184 training and 208 evaluation entries. **O** Compare accepting positive predictions against taking every signal. Count rejected opportunities as zero. Require a positive paired weekly lower bound on incremental profit.

**M** `fut-screen.txt` shows 414,576 training rows and −27.9 net for trees. **O** Skip direction pretraining, regime labels, learned sizing and stop probabilities without stops. Share replay and timestamp checks with listings. Share no weights. Slippage training awaits actual quotes.

## 4. Thirty-coin repeat [O]

Yes. Monthly from April 2022, rank then-listed USDT perpetuals excluding the original four by prior month’s quote turnover. Take 30 with 60 days’ history, breaking ties alphabetically. Retain subsequent delistings through settlement. Unresolved exits invalidate the run. For the 24-hour diagnostic use the same F1 thresholds around the clock, enter at the next open as originally screened and exit 288 bars later. Keep stakes equal and gross exposure capped at wallet value.

Charge 5 fee plus 5 slippage per side, stress slippage to 10, include actual funding. Resample all coins jointly in circular seven-day blocks including idle days, 20,000 draws, seed 7. Divide resampled summed net by resampled count. Require ≥400 trades or baskets, positive stressed means both years and after deleting the best rolling week, and stressed 2.5th percentile above zero.

## 5. Vote [O]

Run F1 first with its 24-hour diagnostic, then ranking. Cap each CPU replay at one day. Count 36 prior screen looks, two exploratory variants here and three new looks. Only two intraday candidates qualify, hence the 2.5% cutoff for each. Log model comparisons separately and bar them from selection. If neither rule passes, stop unopened. Otherwise freeze the first passing candidate for one authorized sealed look. Stop if its stressed one-sided 95% lower bound is ≤0 or count below 400. Keep money locked.

**O · Probability of ending with a day-trade robot beating costs in the sealed period — 3%.**
