# Runbook: paper trading

Paper mode runs a strategy on live data with simulated fills. It cannot sign or broadcast, and it
only reads the store, so it is safe beside `cryptobot-collect.service`. Real trading is not part of
this runbook yet.

## Start

```bash
cryptobot paper --strategy filtered_new_pair [--data-dir P] [--out DIR] [--max-seconds N]
```

- Reads `config/{sim,risk,strategies,alerts}.toml` (`--config-dir` to change).
- Tails the store by cursor. Rows are delivered once `--lag-secs` old (default 60) so the collector
  has stored them; `--poll-secs` (default 5) sets how often it looks. A row stored later than that
  is never delivered, and `paper-compare` shows it as a difference.
- `--from` starts in the past (catch-up in one-hour windows, then it follows live); `--until` ends
  the run at a data instant. Without either it runs until Ctrl-C or SIGTERM.
- Run folder: `--out`, else `<data-dir>/paper/<start ms>-<strategy>/`. It holds `audit.jsonl`
  (append-only, one JSON record per line: `run_start`, `decision`, `fill`, `reserves`,
  `kill_switch`, `run_end`; every record has `"mode":"paper"`), `status.json` and `alerts.log`.
  Nothing is written into the store.
- A `decision` record holds the intent, the risk decision and every compared value. A `fill`
  record holds the simulated fill or the reason it was never sent. `reserves` records hold the real
  `Sync` reserves of a filled pair for `--reserve-blocks` blocks after the fill, so the simulator's
  error can be measured later.
- If the audit log cannot be written, the run stops and returns no more intents.

## Watch and stop

| Command | What it does |
|---|---|
| `cryptobot status [--run-dir D]` | Mode, strategy, model (`none` for rule-based strategies), kill switch, open positions, today's result (UTC day), last row age. Reads the newest run under `<data-dir>/paper/` unless `--run-dir` is given. |
| `cryptobot stop [--reason R]` | Sets the kill switch. The loop checks it before every intent: buys are rejected with `KillSwitch`, sells are still allowed. |
| `cryptobot resume` | Clears it. |

The switch is the file `<data-dir>/paper/kill_switch.json`, so it survives a restart and stays set
until `resume`. Both commands append to `<data-dir>/paper/control.jsonl`. If the file cannot be
inspected the loop treats the switch as set. The daily loss lock (`risk.toml`
`daily_loss_limit_wei`) is separate: it locks buys until the next UTC day.

## Restart after a crash

1. `cryptobot status` shows the last state; `audit.jsonl` is complete up to the last line.
2. Start `cryptobot paper` again. A new run folder is created. Paper positions are not carried over
   (the book lives in memory), so a restart starts flat; the old run's audit log stays as it was.
3. Check the collector first (`systemctl --user status cryptobot-collect`, `cryptobot data report`).

## Compare with replay

`cryptobot paper-compare --run-dir <run folder>` replays the run's strategy over the same span
from the store and lists decisions and fills that exist on one side only. No differences expected
unless a row was stored late or the kill switch was used.

## Alerts

`config/alerts.toml` picks the sink: `file` (JSON lines, relative to the run folder, or to
`<data-dir>/paper` for `stop`/`resume`) or `stdout`. Alert text is redacted (private-key-shaped
hex, bot tokens, long mixed tokens), and a failing sink never stops trading or the kill switch.
Telegram is not implemented; it would be one more sink reading its token from a file outside the
repository.

| Alert | Meaning | Do |
|---|---|---|
| `collector_stalled` | No new row for `stall_after_secs` while the feed is caught up. | Check the collector service and RPC endpoints. |
| `data_gap` | The store holds a gap row; strategies see pairs as stale until a new sync. | `cryptobot data report`; decide whether to trust the results of that period. |
| `daily_loss_lock` | Realized loss reached the daily limit; buys are locked until the next UTC day. | Nothing to do; review the day. |
| `kill_switch` | `stop` or `resume` ran. | Confirm it was you. |
| `daily_summary` | Result and open positions at each UTC day change (event time, so a catch-up emits one per day). | Read it. |

Not implemented yet: the `NoOpinion` spike alert (there is no model strategy to produce it).
