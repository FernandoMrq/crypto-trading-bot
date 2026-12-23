# Brainstorm: the day-trade robot and an app with several robots

You are one of three independent advisers (Codex Astra 6.3, Claude Opus 5.6, DeepSeek Flash 4.1). Nobody sees the others' first answer. Read-only work: change no file except your own report, start or stop no service, send no order, touch no key. You may read the repository the repository (CLAUDE.md, .docs/research/*.md, research/*.py, crates/*) and run short read-only calculations. Mark every claim as measured (say where), sourced (give the link) or opinion.

## What the user wants (translated)

"The new-coin robot stays as one of the robots, paused. The other one, which we will train now, is day trade, and I want to focus on it. The program must have the option of which robots stay on. I need UI and UX tips, how the day-trade robot should be, every resource it will use, whether using the GPU is worth it (AI is usually better with GPU), more data in the trade table, and choosing how to operate." Earlier: wants reaction close to 0 ms if possible, wants estimated against real results including API response times, a sandbox if one exists, one currency selector USDT/BNB, a paper wallet with starting value and reset. Real money stays locked: this is about paper trading and validation.

## Facts

- Machine: one Linux desktop, 16 threads, 62 GB RAM, GTX 1660 Super 6 GB, about 290 GB free on NVMe. Home internet in Brazil; IPv6 broken. One developer.
- Stack: Rust workspace (ports and adapters: core, store, collect, sim, strategies, model with ONNX through tract, exec paper loop, app in egui), Python research with LightGBM. systemd user services. Architecture contract in CLAUDE.md.
- New-coin robot: a decision takes 0.9 ms on one core, the model alone 0.008 ms. Training 100 small trees on 37 thousand rows takes 0.2 s on 4 cores; on 1 million rows 3.4 s on CPU and 2.2 s in LightGBM's GPU mode (not confirmed that it ran on the NVIDIA card).
- Day-trade data on disk: Binance spot 1 s candles June to November 2026 for BTC, ETH, SOL, XRP (USDT); 1 m candles from June 2025 with taker-buy volume; the collector stores 1 m candles of BNB, BTC, ETH, CAKE every minute. No order book, no individual trades, no funding or open interest.
- First day-trade study, .docs/research/daytrade-scenarios.md: long-only LightGBM on 1 m bars, horizons 5, 15 and 60 min, 10 bps fee per side. NO EDGE: -28.6 bps per trade [-41.0, -14.5] over 601 trades, -6.6 bps before any cost, rank correlation about zero. One second or five seconds of delay changed nothing: speed was not what was missing. November and 1 to 20 December are now used as a test and are no longer unseen.
- Binance has a Spot Testnet and a Demo Mode; testnet prices are separate from the live market.
- The app today: Saúde, Robô ao vivo, Controles, plus a Configurar screen finished but not merged; a selector of run (Teste principal | Prova na rede). Screens in this folder: book-trades.png, book-trade-details.png, follow-proof.png, controls.png, config-normal.png.

## Answer these, in this order

1. **The day-trade robot.** What exactly should it trade (venue, spot or futures, pairs, long only or both sides), at what horizon, and with which signal hypotheses? Give at most four hypotheses ranked by the chance of surviving fees, each with why someone on the other side would be losing that money, and what kills it. Say plainly if you think retail day trading here has no realistic edge, and what the best honest use of the effort is then.
2. **Data and resources.** Which data to collect or download first (order book, trades, funding, liquidations, several exchanges), volume per day on disk, and from where for free. Which component decides, which executes.
3. **Model and GPU.** Trees, small network or sequence model, for which input and how many rows; does 6 GB of VRAM change anything; what would have to be true for the GPU to pay. Separate training from live inference.
4. **Speed.** What latency is reachable from a home in Brazil to Binance and what horizon that allows. What "0 ms" would take and whether it matters for your hypotheses.
5. **Validation.** Protocol with data nobody has looked at, number of trades needed, costs, the "estimated, simulated, real" comparison for a central exchange (testnet, demo mode, or recording the live book and simulating the queue), and the number that ends the project.
6. **How the user operates it.** Which choices to expose (pairs, amount per trade, stop, target, hours, daily loss limit, aggressiveness) and which must stay locked, so the user can choose how to operate without breaking the test. Presets or fields?
7. **UI and UX for several robots.** How to turn robots on and off, compare them, share or split the wallet, name things in plain Portuguese, and what the first screen shows. Propose the screen list and one text wireframe of the main screen at 1280x750 points. Look at the screenshots and say what to remove.
8. **Trade table.** Columns for a day-trade robot, in order, that fit 1280 points; what goes to the details. Which business numbers matter for validation (for example fee share of gross gain, average gain against average loss, worst sequence).
9. **First two weeks.** The smallest sequence of steps that gives a real answer soonest, with a stop point after each.

At most 1200 words. End with: the three decisions you are most sure of, the two you are least sure of, and the one question only the user can answer.
