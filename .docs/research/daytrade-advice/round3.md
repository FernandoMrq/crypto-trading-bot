# Round 3: the classic strategies

Same rules as before: read-only, change no file except your own report, start or stop no service, send no order, touch no key, never download or look at 2024-01 to 2025-05. Mark claims as measured (where), sourced (link) or opinion. Do not agree out of politeness: the user wants a debate.

The user brought a text about the most used strategies and asked whether you had considered them. Its claims, to be judged and not trusted:

- No strategy is proven best; most individuals lose at day trade. Among common ones, trend following over periods longer than a day has the most evidence.
- Strategies: trend/momentum (days to weeks), swing trade (2 to 15 days, corrections inside a larger trend), breakout with volume (hours to days), mean reversion with RSI or Bollinger (minutes to days), scalping (seconds to minutes), grid and arbitrage between exchanges (continuous).
- Evidence: one study of over 3,000 coins found a trend signal that survives trading costs; another found that with costs and daily swings several momentum portfolios end up liquidated; in one test 6-hour windows balanced signal and cost better than 1-hour ones.
- Coins: liquidity decides. BTC, ETH, SOL, XRP in that order.
- Risk: at most 1% of capital per trade; with a target twice the stop, break-even at about 33% of wins before fees.
- Tax in Brazil: national exchange, exempt up to R$ 35 thousand sold per month, then 15% to 22.5%; foreign exchange, 15% on the yearly net gain; swaps count as sales.
- Always compare with simply holding BTC.

We then ran those strategies with textbook parameters, fixed before any result. In .docs/research/daytrade-advice/: classic.md (rules and pass mark), classic.txt (results), classic-check.txt (grid check and, after the fact, trend rules pooled over the three periods), classic_screen.py and classic_check.py (code). The decisions so far, with both earlier rounds, are in ../daytrade-decisions.md. By the fixed pass mark nothing passes. But the 20-day-high rule and the 28-day momentum rule have positive pooled timing whose interval barely excludes zero, chosen after seeing 9 rules.

Short calculations allowed (about a minute each, marked exploratory) on ~/.local/share/cryptobot-datasets/binance-spot-1h-dev (2017-2023) and binance-um-dev.

Answer in this order, at most 900 words:

1. **Had you considered these?** For each of trend over weeks, swing, breakout, mean reversion, scalping, grid, arbitrage between exchanges: did you weigh it in rounds 1 and 2, and does it deserve a place now? One line each.
2. **Attack our numbers.** The strongest objection to classic_screen.py and to reading the trend result as real (four coins that survived, the 2017-2021 bull market, spot long-only, few trades, choice after the fact). Find a mistake if there is one.
3. **Attack the text.** Which claims are wrong, out of date or missing something. Find the studies it means and say what they really measured. Check today's Brazilian tax rule in an official or recent source.
4. **Slow trend against day trade.** Argue for or against replacing the day-trade focus by a slow trend robot (days to weeks, long or cash). Compare it with holding BTC, and with holding a smaller fixed amount of BTC. Say what the user would really feel: trades per year, months under water, worst fall.
5. **Trained AI on top.** With a slow trend rule as the base, what is worth training together, with how many truly independent examples, and what is not.
6. **Your vote.** Rank at most four tests to run next, including the two agreed in round 2 (ranking about 30 coins; crowded side on 30 coins). Exact rule, costs, pass mark, number of looks, and which one, if any, deserves the single opening of the sealed period.

End with two lines: the probability that a slow trend robot beats holding a fixed amount of BTC with the same average exposure, after costs, in the sealed period; and the same for any day-trade robot beating zero.
