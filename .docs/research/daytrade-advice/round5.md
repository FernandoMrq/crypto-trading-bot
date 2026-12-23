# Round 5: review everything the three of you found

Read-only: change no file except your own report and scratch files, start or stop no service, send no order, touch no key,
download nothing. 2024-01 to 2025-05 stays sealed. Everything after 2023-12 (1-second candles after 2026-08, new-coin days after
2026-12-14) is kept for one confirmation by the coordinator: do not open it.

In round 4 each of you explored alone. Now each of you gets all three reports, in
`.docs/research/daytrade-advice/`: `astra-4.md`, `opus-4.md`, `deepseek-4.md`. Read also `.docs/research/robots-results.md`
(everything trained and tested so far, updated today) and `.docs/research/robots-protocol.md`.

## New since round 4

- The skipped-quarter bug Astra found is fixed; Opus's signals went into version 2 of the learner.
- Version 4 of the learner (vetoes, volatility cap, BTC trend votes as a brake) earned +76% and +12% a year with falls of 34%
  and 28%. **A control without any model did about the same**, so the gain is the brake, not the learning.
- Crowded side on 30 futures: 8 h loses, 24 h not distinguishable from luck. Ranking futures: fails.

## What to answer, at most 800 words

1. **Errors.** Try to break each candidate of the other two and version 4 with its control: future data, costs, dead coins, a few
   trades carrying it, idea chosen after seeing the years. Recompute at least one number that matters (up to 10 looks, listed).
2. **Your own.** What do you withdraw or change after reading the others?
3. **Combine.** Do two of the findings make one better robot? Give the exact rule. No more than one.
4. **Vote**, for every candidate (funding carry, spot/perpetual hedge, weekend trend, BTC-trend brake on the 30-coin list, version 4,
   and each of DeepSeek's): build on paper money now, confirm first on the kept data, or drop. With your probability that it
   beats its fair comparison over the next 12 months after costs.
5. **The one confirmation.** Which at most three rules should be run once on the kept data, and what exact mark passes each?

## Open questions on DeepSeek's Rule A (new coins, +61% per trade)

- Our paused new-coin robot already lives off this pattern: scripted launches that rise for minutes and are drained near 10 minutes
  (`.docs/research/newcoins-scenarios.md`, `daily-walkforward.md`). What is new here, if anything?
- Tax and sellability come from the first snapshot that has them. Was that snapshot available 60 seconds after creation?
- Prices come from the pool's reserves as our collector received them. Could a buyer have acted at that moment, with our measured delay?
- One operator may be behind many creators. How many independent bets are there, and what happens if the operator reacts?
- The simulator pays any exit from the pool's reserves. Which sells would have failed?

## Who recomputes what

- **Astra:** Rule A, with only what was known at 60 seconds, on 2026-11-29 to 2026-12-14. Script trace: `.tmp/orca-dt/deepseek-4.err`.
- **Opus:** the spot/perpetual hedge, and the BTC-trend brake with its control (`v4-control.py`): is it more than BTC trend alone?
- **DeepSeek:** the funding carry and the weekend trend. Scripts: `.tmp/orca-dt/explore-opus/`.

Same limits as round 4: 4 CPU threads, 8 GB of memory, scripts of about a minute, scratch files in your own explore folder.
