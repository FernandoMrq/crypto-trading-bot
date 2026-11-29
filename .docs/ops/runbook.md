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

# Runbook: bot wallet (feature `live`)

The bot has its own wallet. It is created only by a binary built with `--features live`; the
default build cannot hold a key or sign.

```bash
cargo build --release --features live
cryptobot wallet new [--keystore-dir P] [--password-file F]    # prints only the address
cryptobot wallet address [--keystore-dir P]                    # reads the address, no password
cryptobot wallet check [--keystore-dir P] [--password-file F]  # decrypts, verifies, prints the address
```

- **Where**: `~/.config/cryptobot/keystore/wallet.keystore.json` (directory `0700`, file `0600`).
  A directory inside a git repository is refused, and `new` never overwrites an existing keystore.
- **Password**: a hidden prompt (asked twice for `new`, at least 12 bytes), or `--password-file`
  / `CRYPTOBOT_KEYSTORE_PASSWORD_FILE` naming a file with mode `0600` or stricter (for example a
  systemd credential). Never a command-line argument or a plain environment variable.
- **Output**: only the public address. The key is generated locally, encrypted with scrypt
  (`n=2^18, r=8, p=1`) and AES-128-CTR, and zeroized in memory on drop.
- **Watch and fund with MetaMask**: import the file (MetaMask > account menu > Import account >
  type "JSON File" > choose `wallet.keystore.json` > enter the password). Fund only an address
  verified by decryption: the one `wallet check` prints, or the one MetaMask shows after the
  import. `wallet address` only reads the stored, unverified `address` field of the file, so
  never fund from it alone. The cap on the balance is the first risk limit.
- **Safe file handling**: the keystore and password file are opened without following symlinks
  and must be regular files owned by you with no group or other access; the keystore directory
  must be `0700`, owned by you, and outside any git repository (a `.git` file counts).
- **Backup**: copy the keystore file and remember the password, both kept outside the repository
  and apart from each other. Losing either loses the funds; there is no recovery.
- **Never** paste the key, the password or the keystore contents into a chat, an issue, or an AI
  session. Nothing in the bot asks for them there.
- Before any signing, the address derived from the decrypted key must equal the keystore address;
  a mismatch refuses to start.

# Runbook: live transaction path (feature `live`)

Nothing in this repository sends a transaction by itself. `live::Executor` is the only code that
broadcasts, and it refuses to start unless `config/live.toml` has `enabled = true` **and** a
`gate_token` that matches the configuration (issued by the live gate, which also binds every cap:
changing one invalidates the token). The shipped file has `enabled = false`.

```bash
cryptobot live status [--live-config config/live.toml] [--journal-dir D]   # config verdict, journal counts
cryptobot live reconcile [--rpc-config config/rpc.toml] [--journal-dir D]  # reads the chain, never sends
```

- **Journal**: `~/.local/state/cryptobot/live/journal.jsonl` (append-only, `fsync` per record,
  `0700` directory, one writer enforced by `journal.lock`). Never edit it; a damaged line before
  the last one stops the bot.
- **Restart**: run `reconcile` (the executor refuses new transactions while any entry is
  unresolved). `prepared` entries close as `crashed_before_signing`; `signed` and `unknown`
  entries are resolved from the receipt, from the wallet's transaction count (`replaced`), or
  after intent expiry plus 2 minutes as `dropped`. Reconciliation never re-broadcasts.
- **Stuck transaction** (`Stuck` in the reconcile report): `Executor::cancel` replaces it with a
  zero-value self-transfer at the same nonce under `max_gas_price_wei`.
- **Protected endpoints** (checked 2026-11-29 by documentation only, no transaction sent): free
  BSC private-submission endpoints exist: 48 Club `https://rpc-bsc.48.club` and BlockRazor
  `https://bsc.blockrazor.xyz` (no authentication). Neither was exercised; set `submission =
  "private"` only after a supervised test on the fork. A failed private submission never falls
  back to the public endpoint.
- **Fork tests** (`anvil` is not installed here): start `anvil --fork-url <BSC RPC> --chain-id 56
  --port 8545`, then `FORK_RPC_URL=http://127.0.0.1:8545 cargo test -p bot-live --test fork --
  --ignored`. The test panics unless the URL host is `127.0.0.1` or `localhost`.
