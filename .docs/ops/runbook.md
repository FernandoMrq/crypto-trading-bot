# Runbook: paper trading

Paper mode runs a strategy on live data with simulated fills. It cannot sign or broadcast, and it
only reads the store, so it is safe beside `cryptobot-collect.service`. Real trading is not part of
this runbook yet.

## Start

```bash
cryptobot paper --strategy filtered_new_pair [--data-dir P] [--out DIR] [--max-seconds N]
cryptobot paper --strategy model_signal --model-dir <model.onnx + model.json folder> [...]
```

- Reads `config/{sim,risk,strategies,alerts}.toml` (`--config-dir` to change); `model_signal`
  also reads `features.toml` and needs `--model-dir`. For the veto-only Laya advisor, pass
  `--laya-url http://127.0.0.1:8000 --laya-revision <revision>` plus optional
  `--laya-timeout-ms` (1000) and `--laya-min-win-probability` (0.5); it posts to
  `POST /v1/systemone` and failure/timeout keeps the numeric decision.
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

## Wrong clock after boot

- **Symptom**: the machine booted with the wrong time: the journal and run folder names carry
  future or past times, and `cryptobot status` ages look wrong. `timedatectl` shows `RTC time`
  far from `Universal time`.
- **Operator step** (needs root), once the system clock is synchronized: `sudo hwclock --systohc`.
- Both services wait up to 5 minutes for NTP before starting; `journalctl --user` says
  `clock not synchronized` if they started without it.
- If the clock steps back more than 60 s under a running paper service, it exits with
  `clock stepped back` and systemd restarts it 60 s later into a new run that starts flat; nothing
  to do.

## Forward run as a service

`deploy/cryptobot-paper.service` runs `model_signal` (fold 3 of dataset `2dc19c2f79b9`) from
2026-12-22T00:00Z, the end of its dataset. Its header has the install steps and explains the one
value that differs from `config/`: `latency_blocks = 40`.

- Follow: `cryptobot status`. Stop for good: `systemctl --user disable --now cryptobot-paper`.
- Decisions show up about 90 seconds after the fact (`--lag-secs 90`): a row stored later than
  that is dropped, so a longer collector outage loses rows for this run (restart it to replay). Fills are simulated at event time,
  so results are not affected.
- A restart replays from the start into a new run folder: about 10 s per hour of data (36 h took
  6 min 17 s on 2026-12-23).
- **Restarting while buys are paused empties the replay**: the run reads the switch as it is now,
  so every buy of the replayed period is refused and the new run has no trades. `cryptobot resume`
  first.
- `paper-compare` needs the same `--config-dir` and `--model-dir` as the service.
- It cannot show how the token's operator would react to a real buy.

## Real check

What each order would have delivered on the network, beside what the paper fill assumed. Nothing
is sent and no key is used.

- `deploy/cryptobot-paper-real.service` (a second paper run with a short lag, folder
  `<data-dir>/paper-real`) and `deploy/cryptobot-real-check.service` (the check). The first one's
  header has the install steps and what the short lag loses; installing does not touch the running
  units.
- By hand, on any running paper folder: `cryptobot real-check --run-dir <folder>`, with
  `--rpc-config` and `--config-dir` as needed. Only orders written after it starts are checked.
  On `cryptobot-paper` (90 s behind) every order comes out `expired`.
- Follow: `journalctl --user -u cryptobot-real-check -f`. Results:
  `<folder>/real.jsonl`, one line per order:
  `{"kind":"real_order","side":"buy|sell","pair":"0x…","token":"0x…","decision":{"available_at_ms":N,"seq":N},"seen_ms":N,"done_ms":N,"delay_ms":N,"quote_ms":N|null,"simulate_ms":N|null,"block":N|null,"outcome":"filled|failed_slippage|expired|unsellable|rugged|unavailable","amount_in":"…","amount_out":"…","gas_wei":"…","tax_bps":N|null,"detail":null|"…"}`
- `unavailable` is not a result: a node failed, or a sell's buy was never `filled` by the check.
- The settlement rule, what is measured and what is assumed are at the top of
  `crates/bot/src/real_check.rs`. Compare with the paper fill of the same `decision` cursor, pair
  and side in the same folder's `audit.jsonl`.
- A restart repeats no order; checked holdings are read back from `real.jsonl`.

## Candle robot (Tendência do Bitcoin)

`cryptobot robot trend` holds part of a paper wallet in BTC and the rest in USDT, by the slow
trend rule (`btc_trend`): once a day, after the UTC daily candle closes. It reads public Binance
data, holds no key and sends no order. The rule is **in test**, not proven. Fills: buy at the best
ask, sell at the best bid, fee 0.10%; differences under 5 USDT are skipped.

Install (the header of `deploy/cryptobot-robot@.service` has the same steps), from the repository
root:

```bash
cargo build --release -p cryptobot
mkdir -p ~/.local/share/cryptobot/robot-bin ~/.config/systemd/user
cp target/release/cryptobot ~/.local/share/cryptobot/robot-bin/
cp deploy/cryptobot-robot@.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now cryptobot-robot@trend
```

- **Update**: `systemctl --user stop cryptobot-robot@trend`, copy the new binary, start it again.
- **Remove**: `systemctl --user disable --now cryptobot-robot@trend`, then delete
  `~/.config/systemd/user/cryptobot-robot@.service` and `robot-bin/`, and
  `systemctl --user daemon-reload`. `<data-dir>/robots/trend/` keeps the history; delete it only
  to forget the paper wallet.
- **Follow**: `journalctl --user -u cryptobot-robot@trend -f`. Only errors are logged.
- **Files** in `<data-dir>/robots/trend/`: the ones listed under **Robôs** below, plus
  `state.json` (the robot's own; do not edit) and `archive/<at_ms>/` after a reset.
- **Restart and late start**: the robot decides at once from the last closed candle, and never
  twice for the same one.
- **Bad or missing data**: nothing is traded, the status says why in Portuguese, and it tries
  again after 30 s, then 1, 2, 4 and at most 5 minutes.
- **Pause**: no buying; the rule still sells. **Reset**: sells the paper position at the best bid,
  moves the files to `archive/<at_ms>/` and starts again; it waits while there is no price.
  `control.jsonl` stays where it is.
- A `state.json` that cannot be read stops the robot with an error rather than starting over.

## Desktop app

`cargo run --release -p app` (binary `cryptobot-app`). Besides showing health and the current run,
it can do these things, and no others:

| Where | Action | What it runs |
|---|---|---|
| Robô ao vivo, Controles | Pausar compras (one click) / Retomar compras (confirmed) | The `cryptobot stop` / `resume` switch: writes `<data-dir>/paper/kill_switch.json`, appends to `control.jsonl` and sends the same `kill_switch` alert, as `config/alerts.toml` of the repository says. |
| Controles | Iniciar, Parar, Reiniciar robô (confirmed) | `systemctl --user start\|stop\|restart cryptobot-paper.service` |
| Controles | Reiniciar coletor (confirmed) | `systemctl --user restart cryptobot-collect.service` |
| Robôs | A robot's switch on (confirmed) | `systemctl --user enable --now <unit>` |
| Robôs | Switch off → Desligar o serviço | `systemctl --user disable --now <unit>` |
| Robôs | Switch off → Pausar (não abre novas posições) | Moedas novas: the `cryptobot stop` switch. Candle robots: a line in their `control.jsonl`. |
| A candle robot → Ajustes | Pausar, Retomar (confirmed), Zerar e recomeçar (confirmed) | A line in `<data-dir>/robots/<id>/control.jsonl` |
| Trabalhos | Rodar replay do último dia | `systemd-run --user` transient service `cryptobot-job-<name>.service` (`Nice=10`, `MemoryMax=2G`) running `cryptobot replay` for the last closed UTC day (`filtered_new_pair`, `--progress`), writing `<data-dir>/runs`. It keeps running after the window closes. |
| Trabalhos | Cancelar trabalho (confirmed) | `systemctl --user stop cryptobot-job-<name>.service`, which stops the whole job cgroup. |

- **Pausar compras is the emergency stop**: never disabled, one click also with a confirmation
  open ("Pausar compras agora"), and independent of the service actions and of what the window
  has read. Without a reading the button pauses.
- The outcome shown is read back from the switch or from `systemctl --user show`; a failed command
  shows its error. A restart can take minutes (the unit waits for NTP, and stopping allows
  120 s); after 500 s the window kills the `systemctl` it ran, which does not cancel what systemd
  was asked to do. `systemctl show` and `df` get 10 s. A reading older than 30 s is announced on
  every screen.
- The window runs `/usr/bin/systemctl`, `/usr/bin/systemd-run` and `/usr/bin/df`. Controles shows
  the data folder in use (`CRYPTOBOT_DATA_DIR`, empty counts as unset); the service buttons always
  act on the real units, and say so when the folder is not the default one.
- **Trabalhos** keeps each job in `<data-dir>/jobs/<name>/`: `job.json` (typed command and unit),
  `job.log` (last lines shown with **Ver registro**) and `progress.json` (last `--progress` line).
  Closing and reopening the window finds running and finished jobs again; a job whose process
  ends without the final progress line or with a systemd failure is shown as **Falhou** with the
  result and last log line. Starting refuses with less than 40 GB free or while another heavy
  job is running, and says why.
- Restarting the collector leaves a hole it fills from history, except token snapshots more than
  2 minutes late. The running paper service never sees a row stored more than 90 s late: after a
  longer stop, restart it too.
- **Real money** is a locked switch with its requirements, read from the repository the binary was
  built from (`config/`, `.docs/ops/live-enablement.md`), the data folder and the keystore's
  existence. Nothing in the app can turn it on. The fill-error bound of the live gate is not listed.
  - `config/verdict.json` is read as `{"decision": "go" | "no-go", "model_hash": "<sha256 of the
    model.onnx>"}`, and `verdict_sha256` in `config/live.toml` must be the sha256 of that file;
    anything else does not count.
  - `config/live.toml` is checked with the rules of `crates/live/src/preflight.rs` (unknown or
    missing keys, limits, chain, URLs, directories). The wallet needs a non-zero address and a
    non-empty keystore file, which is not opened.
  - Paper days and trades count runs with the same strategy, version, model, risk rule version and
    order `config_hash` (`sim.toml` and the risk limits are not in any of these). A run counts
    from the moment it started, so what it replayed does not. Days are the union of those periods;
    a trade is one pair bought at one instant.
  - The checklist line is never "ok": with a matching `checklist_sha256` and a signature it says
    "não deu para conferir", because only `cryptobot live` can verify the signature.
  - A log with a line longer than 32 MB, or that is not a regular file, makes the days and trades
    lines "não deu para ler".

### Robôs (first screen)

| Robot | Unit | Reads and writes |
|---|---|---|
| Moedas novas | `cryptobot-paper.service` | `<data-dir>/paper/`, as before. Its card opens **Robô ao vivo**. |
| Tendência do Bitcoin | `cryptobot-robot@trend.service` | `<data-dir>/robots/trend/` |
| Todas as estratégias | `cryptobot-robot@learner.service` | `<data-dir>/robots/learner/` |
| Day trade | `cryptobot-robot@daytrade.service` | `<data-dir>/robots/daytrade/` |

- A unit that is not installed shows **Em teste**; its switch and settings are disabled.
- A candle robot's folder: `status.json`, `trades.jsonl`, `equity.jsonl` (written by the robot) and
  `control.jsonl` (written by the window), in the format of
  `.docs/plans/2026-12-23-several-robots.plan.md`. A missing file reads "Ainda não começou"; a line
  that does not parse is skipped; a `status.json` that does not parse is announced on the card.
  Only the last 4 MB of each list are read.
- A pause or a reset is a request: the card says so until the robot applies it.
- Top figures add the wallets in the chosen currency. Candle robots keep USDT; in BNB they are
  converted at the newest price, past trades too. Moedas novas is left out of the total while its
  USDT figures have no price (the first seconds after opening the window).
- "Hoje" is since 00:00 UTC, the day of the daily candles. "Pior queda" is the largest share lost
  from a peak of the wallet.

### Trades and the fictitious wallet

Every row of the three lists on Robô ao vivo opens its details (click, or Enter on the focused
row; Esc closes).

- **Per trade**: spent = every buy; received = the sell; network fees = every gas payment on that
  position; result = received - spent - fees; percent = result / spent. The 0.25% exchange fee
  and the token tax are already inside the price and are not subtracted again. The gas of a failed
  order that left no position belongs to no trade, but the wallet still loses it.
- **Three figures, never mixed**: *Estimado* is the model's expected value before buying,
  *Simulado* is what the paper run recorded, *Real na rede* comes from `real.jsonl` **in the
  shown run's own folder**. The main run reads "ainda não medido"; the figures of
  `cryptobot-real-check` are under **Prova na rede** (below).
- **Tempo para decidir** needs the `timing` lines of the audit log; a run of an older binary
  shows "não medido".
- **Wallet**: `<data-dir>/paper/wallet.jsonl`, one line per change, the last valid one counts:
  `{"at_ms":N,"initial_wei":"…","since_ms":N}`. Without it: 0.1 BNB from the run's start. The
  starting value is kept in BNB, so its USDT figure follows the price at the wallet's start and
  changes after a reset.
- **Zerar carteira** appends a line with `since_ms` = now: the totals, days, curve and lists of
  that screen start there, nothing is deleted, and a position opened before it never counts.
  **Desfazer** appends the previous wallet again. The top bar still shows the whole run's open
  positions: that is what the bot holds.
- "!" marks a purchase the wallet could not have paid for; the bot itself does not check it.
- A list or curve left empty by a reset says so, with **Desfazer** there too.

### Waiting states and the second run

- **Reconstruindo o histórico**: the robot is more than 5 min behind (normal: 96 to 100 s) and
  getting closer, or its unit started after the last `status.json`. The screen shows how far it
  got, what is left and the time at the pace seen; nothing is flagged late meanwhile. A silent
  status, or a replay that gains nothing on the clock for 2 min, is flagged as before.
- **Coletor reiniciando**: the collector started and no event arrived since. It probes its
  nodes first (109 s measured); after 5 min, or when systemd is restarting it by itself, the
  usual late/problem states apply.
- **Teste principal | Prova na rede**: shown while `<data-dir>/paper-real/status.json` exists.
  Both are fictitious money. The second has its own `paper-real/wallet.jsonl`; the top bar and
  Saúde stay about the main robot.

## Compare with replay

`cryptobot paper-compare --run-dir <run folder>` replays the run's strategy over the same span
from the store and lists decisions and fills that exist on one side only. `model_signal` runs also
need `--model-dir <folder with model.onnx and model.json>` and should be given the same
`--laya-url`/`--laya-revision`/timeout/threshold flags as the paper run. No differences expected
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

Not implemented yet: the `NoOpinion` spike alert.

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
broadcasts (a test checks `send_raw` has one caller), and it refuses to start unless
`config/live.toml` has `enabled = true` **and** a `gate_signature` that the bot wallet made over
that exact file. The signature covers every other value in it (caps, chain id, wallet,
submission mode and `submit_url`, `read_urls`, journal and kill-switch directories,
`max_tax_bps`, `daily_loss_wei`, `max_ttl_ms`, `confirm_blocks`, `verdict_sha256`,
`checklist_sha256`), so any edit, a raised cap included, needs a new approval. The shipped file
has `enabled = false` and no signature. There is no `live run` yet; it belongs to the live-gate
slice.

```bash
cryptobot live status  [--live-config config/live.toml] [--journal-dir D]  # verdict, journal counts; read-only
cryptobot live reconcile [--live-config ...] [--journal-dir D]             # reads the chain, never sends
cryptobot live approve [--live-config ...] [--keystore-dir K] [--password-file F]
cryptobot live cancel <key> [--live-config ...] [--keystore-dir K] [--password-file F]
```

- **Approve** (the operator's sign-off, needs the keystore password): fill in the config
  (`enabled = true`, `wallet_address`, `verdict_sha256 = sha256sum config/verdict.json`,
  `checklist_sha256 = sha256sum .docs/ops/live-enablement.md`), run `live approve`, and paste the
  one line it prints (`gate_signature = "0x…"`) into the file. It prints nothing else. `live
  status` then says `sending: allowed`. Approve only once the live-gate checklist holds; the bot
  does not yet check the two files against their hashes.
- **Journal**: `journal_dir`, default `~/.local/state/cryptobot/live/journal.jsonl` (append-only,
  `fsync` per record, `0700` directory, one writer enforced by `journal.lock`). Never edit it: any
  complete line that does not parse stops the bot; only an unterminated last line (a crash
  mid-write) is cut off at the next writer's start. After a failed write the process refuses to
  write again until restarted. `live status` reads it without the lock and changes nothing, so it
  is safe while the bot runs.
- **Kill switch**: `kill_switch_dir`, by default the flag `cryptobot stop` sets and `cryptobot
  resume` clears. Set, it stops buys; reconciliation, sells and cancels continue.
- **Caps the executor enforces itself**: per-trade spend, wallet balance, gas reserve, gas price
  (swaps and approvals at most 8/9 of `max_gas_price_wei`, so a cancel's 12.5% bump still fits),
  gas limits, slippage, `max_tax_bps` (a measured tax from the order's snapshot always wins over
  the caller's value), `max_ttl_ms`, and `daily_loss_wei`: buys stop once the UTC day's net BNB
  outflow in the journal (buy spends and gas, less sell proceeds) plus the next spend would pass
  it, so an open position counts as lost until it is sold. The risk decision must be the one made
  for exactly the intent submitted.
- **Restart**: run `reconcile` (the executor refuses new transactions while any entry is
  unresolved). It checks the chain id first. A receipt counts only once it is at or below the
  `finalized` block and `confirm_blocks` (15) deep; until then the entry stays pending.
  `prepared` entries close as `crashed_before_signing`; `signed` and `unknown` entries are
  resolved from a final receipt, as `replaced` when a journaled cancel at the same nonce has a
  final receipt, or after intent expiry plus 2 minutes as `dropped`. Reconciliation never
  re-broadcasts. The next send also refuses unless the chain's transaction count is exactly the
  journal's next nonce.
- **`foreign_nonce_use`** (in the reconcile report or `live status`): the wallet's nonce was used
  by a transaction the journal never signed. The kill switch is set and the entry stays open, so
  nothing more is sent. Treat the key as compromised: move the funds out with MetaMask, create a
  new wallet and start a new journal directory. The bot cannot clear this by itself.
- **Stuck transaction** (`Stuck` in the reconcile report): `cryptobot live cancel <key>` (the key
  as `live status` lists it) replaces it with a zero-value transfer to the wallet itself at the
  same nonce, under `max_gas_price_wei`. It only works through an approved config, after the
  intent's deadline plus 2 minutes, while the nonce is still unused, and only for that one entry;
  it asks for the keystore password. The next `reconcile` records which of the two landed.
- **Submission**: one endpoint, `submit_url`, one attempt: no retry and no failover, public or
  private. An uncertain send is `unknown` until `reconcile` resolves it. With `submission =
  "private"`, `submit_url` must not be one of the `read_urls` hosts.
- **Protected endpoints** (checked 2026-11-29 by documentation only, no transaction sent): free
  BSC private-submission endpoints exist: 48 Club `https://rpc-bsc.48.club` and BlockRazor
  `https://bsc.blockrazor.xyz` (no authentication). Neither was exercised, and a local fork cannot
  exercise them (anvil only sees what is sent to it): the first private submission is a real one,
  so make it with the smallest cap.
- **Redaction**: endpoint URLs are cut to scheme and host in every journal reason and CLI error,
  but keep credentials out of `config/live.toml` anyway (it is in the repository).
- **Fork tests** (`anvil` is not installed here): start `anvil --fork-url <BSC RPC> --chain-id 56
  --port 8545`, then `FORK_RPC_URL=http://127.0.0.1:8545 cargo test -p bot-live --test fork --
  --ignored`. The test panics unless the URL host is `127.0.0.1` or `localhost`. It mines extra
  blocks so receipts become final; it exercises public submission to the fork only.
