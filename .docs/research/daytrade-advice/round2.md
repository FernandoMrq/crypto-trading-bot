# Round 2: debate on strategies, and what is worth training together

Same rules as round 1: read-only, change no file except your own report, start or stop no service, send no order, touch no key, never download or look at 2024-01 to 2025-05. Mark claims as measured (where), sourced (link) or opinion.

Now you see everything. Read first, in the repository the repository:
- .docs/research/daytrade-decisions.md (decisions, results, agreements, differences)
- .docs/research/daytrade-advice/: astra-1.md, opus-1.md, deepseek-1.md (round 1), screen.txt and fut-screen.txt (full result tables), screen.md and fut-protocol.md (rules), screen.py and fut_screen.py (code)
- .docs/research/daytrade-scenarios.md if you need the first study

The tests rejected most first-round ideas, including some of yours. The user asks: "debate trading strategies with them, and things that will be useful to train together". The user wants the robot to be real AI where it helps.

Allowed data for short calculations (about a minute each, CPU, results marked exploratory): ~/.local/share/cryptobot-datasets/binance-um-dev (futures 5m candles, funding, open interest, 2022-2023) and the 2025-06 to 2026-10 spot candles used by screen.py.

Answer in this order, at most 1000 words:

1. **Attack.** Name the weakest point of each other adviser's first answer and one mistake or gap in the two screens' code or rules (leaks, wrong cost, too few looks, wrong unit of resampling). Say where the results changed your mind.
2. **Strategies still worth a test.** At most five, ranked. For each: exact rule (entry, exit, hold, coins), who pays for it, the free data it needs, expected gain before costs against cost, how many trades the development data gives, and the result that kills it. Consider beyond price prediction: ranking many coins against each other (long the strong, short the weak), funding or basis collected with a hedge, listings, volatility and calendar effects, maker entries instead of taker. Say which are still day trade and which are not.
3. **What to train together.** Which targets, models or data should be trained jointly or side by side with the entry signal, and which add nothing: for example direction, volatility, probability of reaching stop or target, a second model that accepts or rejects the rule's trades, position size, market state, expected slippage, many coins in one model, pre-training on long history, sharing anything with the new-coin robot. For each kept item: input, target, rows available, how we know it helped, and the simplest model. Order them by value for effort.
4. **The 30-coin repeat of "crowded side unwinds".** Would you run it? Fix the exact design: which coins (avoid choosing today's survivors), costs for smaller coins, resampling, pass mark, number of looks.
5. **Your vote.** The next two experiments to run, in order, each finishing within one day of machine time, and the result that would make you tell the user to stop looking for a day-trade edge.

End with one line: the probability you give that any of this ends in a day-trade robot that beats its costs in the sealed period.
