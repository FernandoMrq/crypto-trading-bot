//! `cryptobot robot <id>`: a candle robot on paper money. It reads public Binance data,
//! holds no key and sends no order. The files in `<data>/robots/<id>/` follow the contract
//! of `.docs/plans/2026-12-23-several-robots.plan.md`; `state.json` is the robot's own.
//! Money is in millionths of USDT and Bitcoin in satoshis; only the rule uses `f64`.

use std::error::Error;
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bot_core::Amount;
use clap::{Args, ValueEnum};
use collect::binance;
use collect::http::{HttpGet, ReqwestHttp};
use collect::runner::DataDirLock;
use serde::{Deserialize, Serialize};
use strategies::{MIN_CLOSES, Trend, btc_trend};

const SYMBOL: &str = "BTCUSDT";
const DAY_MS: i64 = 86_400_000;
/// How long after the close of a candle the decision waits for it.
const DECIDE_AFTER_MS: i64 = 60_000;
/// Candles asked for: the rule's 57 and room to see a hole.
const CANDLES: usize = 100;
const REFRESH: Duration = Duration::from_secs(30);
const LONGEST_WAIT: Duration = Duration::from_secs(300);
const USDT: i64 = 1_000_000;
const SAT: i64 = 100_000_000;
const DEFAULT_START: i64 = 1_000 * USDT;
/// A reset asking for more than this is not believed.
const MOST_START: i64 = 1_000_000_000 * USDT;
const MIN_TRADE: i64 = 5 * USDT;
/// A Bitcoin price above this, or under 1 USDT, is not believed: the integer math relies on it.
const MOST_PRICE: i64 = 1_000_000_000 * USDT;
/// The fee is one thousandth: 0.10%.
const FEE_DIVISOR: i64 = 1_000;
const BILLION: i64 = 1_000_000_000;
const FILE_CAP: u64 = 1 << 20;
const RESET_REASON: &str = "Reinício pedido no aplicativo";

/// The candle robots there are. The folder name comes from here, never from input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RobotId {
    /// Slow Bitcoin trend
    Trend,
}

impl RobotId {
    fn name(self) -> &'static str {
        match self {
            RobotId::Trend => "trend",
        }
    }
}

#[derive(Args)]
pub struct RobotArgs {
    /// Which robot to run
    #[arg(value_enum)]
    id: RobotId,
    /// Defaults to $CRYPTOBOT_DATA_DIR, else ~/.local/share/cryptobot
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

pub async fn run(
    args: RobotArgs,
    shutdown: impl Future<Output = ()>,
) -> Result<(), Box<dyn Error>> {
    let root = crate::data_root(args.data_dir)?;
    let folder = root.join("robots").join(args.id.name());
    let _lock = DataDirLock::acquire(&folder)?;
    let http = ReqwestHttp::new()?;
    let mut robot = Robot::open(args.id, folder, now_ms())?;
    tokio::pin!(shutdown);
    loop {
        // Every file write is synchronous, so dropping a cycle at an await loses nothing.
        let wait = tokio::select! {
            biased;
            () = &mut shutdown => break,
            wait = robot.cycle(&http, now_ms()) => wait,
        };
        tokio::select! {
            () = &mut shutdown => break,
            () = tokio::time::sleep(wait) => {}
        }
    }
    Ok(())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Position {
    qty: i64,
    opened_ms: i64,
    /// Everything bought and sold since it opened, without fees.
    bought: i64,
    bought_qty: i64,
    sold: i64,
    sold_qty: i64,
    fees: i64,
    reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct State {
    start: i64,
    cash: i64,
    started_ms: i64,
    /// Open time of the candle of the last decision.
    candle_ms: Option<i64>,
    position: Option<Position>,
    votes: u8,
    /// The last best bid seen, and when.
    price: i64,
    price_ms: i64,
    /// For `held_usdt`: the price at the first decision and the shares held since, in billionths.
    start_price: i64,
    share_sum: i64,
    decisions: i64,
    /// The lines of the last decision. Saved with it and appended after, so that a crash
    /// in between neither loses nor repeats them.
    trade_line: Option<String>,
    equity_line: Option<String>,
}

impl State {
    fn new(start: i64, started_ms: i64) -> Self {
        State {
            start,
            cash: start,
            started_ms,
            candle_ms: None,
            position: None,
            votes: 0,
            price: 0,
            price_ms: 0,
            start_price: 0,
            share_sum: 0,
            decisions: 0,
            trade_line: None,
            equity_line: None,
        }
    }

    fn value(&self) -> i64 {
        let qty = self.position.as_ref().map_or(0, |p| p.qty);
        mul_div(qty, self.price, SAT)
    }

    fn wallet(&self) -> i64 {
        self.cash + self.value()
    }

    /// The starting money held in BTC at the average share so far.
    fn held(&self) -> i64 {
        if self.decisions == 0 || self.start_price == 0 {
            return self.start;
        }
        let part = mul_div(self.start, self.share_sum / self.decisions, BILLION);
        self.start + mul_div(part, self.price - self.start_price, self.start_price)
    }

    /// Sells `qty` at `bid`; the trade line when nothing is left.
    fn sell(&mut self, qty: i64, bid: i64, at_ms: i64, why: &str) -> Option<String> {
        let position = self.position.as_mut()?;
        let qty = qty.min(position.qty);
        let proceeds = mul_div(qty, bid, SAT);
        let fee = div_up(proceeds.into(), FEE_DIVISOR.into());
        self.cash += proceeds - fee;
        position.sold += proceeds;
        position.sold_qty += qty;
        position.fees += fee;
        position.qty -= qty;
        if position.qty > 0 {
            return None;
        }
        let closed = self.position.take()?;
        let line = Trade {
            symbol: SYMBOL,
            side: "long",
            opened_ms: closed.opened_ms,
            closed_ms: at_ms,
            value_usdt: money(closed.bought),
            entry_price: money(mul_div(closed.bought, SAT, closed.bought_qty)),
            exit_price: money(mul_div(closed.sold, SAT, closed.sold_qty)),
            fees_usdt: money(closed.fees),
            result_usdt: money(closed.sold - closed.bought - closed.fees),
            reason_in: &closed.reason,
            reason_out: why,
        };
        serde_json::to_string(&line).ok()
    }

    /// Buys up to `spend` USDT at `ask`, never more than the cash pays with the fee.
    fn buy(&mut self, spend: i64, ask: i64, at_ms: i64, why: &str) {
        let spend = spend.min(mul_div(self.cash, FEE_DIVISOR, FEE_DIVISOR + 1));
        let qty = mul_div(spend, SAT, ask);
        if spend < MIN_TRADE || qty == 0 {
            return;
        }
        let cost = div_up(i128::from(qty) * i128::from(ask), SAT.into());
        let fee = div_up(cost.into(), FEE_DIVISOR.into());
        self.cash -= cost + fee;
        let position = self.position.get_or_insert_with(|| Position {
            qty: 0,
            opened_ms: at_ms,
            bought: 0,
            bought_qty: 0,
            sold: 0,
            sold_qty: 0,
            fees: 0,
            reason: why.to_owned(),
        });
        position.qty += qty;
        position.bought += cost;
        position.bought_qty += qty;
        position.fees += fee;
    }
}

#[derive(Serialize)]
struct Trade<'a> {
    symbol: &'a str,
    side: &'a str,
    opened_ms: i64,
    closed_ms: i64,
    value_usdt: String,
    entry_price: String,
    exit_price: String,
    fees_usdt: String,
    result_usdt: String,
    reason_in: &'a str,
    reason_out: &'a str,
}

#[derive(Serialize)]
struct Equity {
    at_ms: i64,
    wallet_usdt: String,
    held_usdt: String,
}

#[derive(Serialize)]
struct Status<'a> {
    robot: &'a str,
    version: &'a str,
    updated_ms: i64,
    state: &'a str,
    message: Option<&'a str>,
    data_ms: i64,
    next_decision_ms: i64,
    evidence: &'a str,
    wallet_usdt: String,
    cash_usdt: String,
    start_usdt: String,
    started_ms: i64,
    positions: Vec<Open>,
}

#[derive(Serialize)]
struct Open {
    symbol: &'static str,
    side: &'static str,
    qty: String,
    entry_price: String,
    entry_ms: i64,
    price: String,
    value_usdt: String,
    bought_usdt: String,
    fees_usdt: String,
    result_usdt: String,
    reason: String,
}

#[derive(Deserialize)]
struct Line {
    at_ms: i64,
    action: String,
    start_usdt: Option<String>,
}

/// What `control.jsonl` asks for.
#[derive(Default)]
struct Asked {
    paused: bool,
    /// The newest reset: when, and the starting money if one was given.
    reset: Option<(i64, Option<i64>)>,
}

struct Robot {
    id: RobotId,
    folder: PathBuf,
    state: State,
    paused: bool,
    failures: u32,
}

impl Robot {
    /// The robot as its folder left it; a new one when there is no `state.json`. A state
    /// that cannot be read is an error: starting over would forget the money.
    fn open(id: RobotId, folder: PathBuf, now: i64) -> Result<Self, String> {
        std::fs::create_dir_all(&folder).map_err(files)?;
        let state = match exec::read_regular(&folder.join("state.json"), FILE_CAP) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(files)?,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                // A reset asked before the first start still sets the starting money.
                let start = asked(&folder)?.reset.and_then(|(_, start)| start);
                State::new(start.unwrap_or(DEFAULT_START), now)
            }
            Err(e) => return Err(files(e)),
        };
        let mut robot = Robot {
            id,
            folder,
            state,
            paused: false,
            failures: 0,
        };
        robot.commit(robot.state.clone())?;
        Ok(robot)
    }

    /// One pass; returns how long to wait for the next one.
    async fn cycle<H: HttpGet>(&mut self, http: &H, now: i64) -> Duration {
        let Err(why) = self.step(http, now).await else {
            self.failures = 0;
            return REFRESH;
        };
        eprintln!("robot {}: {why}", self.id.name());
        if let Err(e) = self.write_status("error", Some(&why), now) {
            eprintln!("robot {}: {e}", self.id.name());
        }
        self.failures = self.failures.saturating_add(1);
        (REFRESH * 2u32.pow(self.failures.min(5) - 1)).min(LONGEST_WAIT)
    }

    async fn step<H: HttpGet>(&mut self, http: &H, now: i64) -> Result<(), String> {
        self.settle()?;
        let asked = asked(&self.folder)?;
        self.paused = asked.paused;
        let (bid, ask) = quote(http).await?;
        (self.state.price, self.state.price_ms) = (bid, now);
        if let Some((at_ms, start)) = asked.reset
            && at_ms > self.state.started_ms
        {
            self.reset(at_ms, start, now)?;
            (self.state.price, self.state.price_ms) = (bid, now);
        }
        // The newest candle that had closed long enough ago.
        let due = (now - DECIDE_AFTER_MS).div_euclid(DAY_MS) * DAY_MS - DAY_MS;
        if self.state.candle_ms.is_none_or(|last| last < due) {
            // Only a sign for the window; the status written at the end is what counts.
            let _ = self.write_status("updating", None, now);
            let closes = closes(http, due, now).await?;
            let trend = btc_trend(&closes)
                .ok_or("A Binance enviou candles que a regra não aceita; nada foi negociado.")?;
            self.decide(trend, due, ask, now)?;
        }
        let state = if self.paused { "paused" } else { "waiting" };
        self.write_status(state, None, now)
    }

    /// The one decision of a candle: trade the difference to the rule's share.
    fn decide(&mut self, trend: Trend, candle_ms: i64, ask: i64, now: i64) -> Result<(), String> {
        let mut next = self.state.clone();
        let bid = next.price;
        let why = reason(trend.votes);
        let share = (trend.share * BILLION as f64).round() as i64;
        let value = next.value();
        let target = mul_div(next.wallet(), share, BILLION);
        let mut trade = None;
        if target - value >= MIN_TRADE && !self.paused {
            next.buy(target - value, ask, now, &why);
        } else if value - target >= MIN_TRADE {
            let qty = if target == 0 {
                i64::MAX
            } else {
                mul_div(value - target, SAT, bid)
            };
            trade = next.sell(qty, bid, now, &why);
        }
        next.votes = trend.votes;
        next.candle_ms = Some(candle_ms);
        if next.decisions == 0 {
            next.start_price = bid;
        }
        next.decisions += 1;
        let wallet = next.wallet();
        if wallet > 0 {
            next.share_sum += mul_div(next.value(), BILLION, wallet);
        }
        let equity = Equity {
            at_ms: now,
            wallet_usdt: money(wallet),
            held_usdt: money(next.held()),
        };
        next.equity_line = Some(serde_json::to_string(&equity).map_err(files)?);
        next.trade_line = trade;
        self.commit(next)?;
        self.settle()
    }

    /// Closes the paper position, moves the old files to `archive/<at_ms>/` and starts again.
    /// `control.jsonl` stays: the app owns it and reads the pause from it.
    fn reset(&mut self, at_ms: i64, start: Option<i64>, now: i64) -> Result<(), String> {
        if self.state.position.is_some() {
            let mut closed = self.state.clone();
            closed.trade_line = closed.sell(i64::MAX, closed.price, now, RESET_REASON);
            closed.equity_line = None;
            self.commit(closed)?;
            self.settle()?;
        }
        // Nothing may be left to append once the files start to move.
        let mut quiet = self.state.clone();
        (quiet.trade_line, quiet.equity_line) = (None, None);
        self.commit(quiet)?;
        let archive = self.folder.join("archive").join(at_ms.to_string());
        std::fs::create_dir_all(&archive).map_err(files)?;
        for name in ["status.json", "trades.jsonl", "equity.jsonl"] {
            let (from, to) = (self.folder.join(name), archive.join(name));
            // A file moved before a crash is not replaced by a newer one.
            if from.exists() && !to.exists() {
                std::fs::rename(from, to).map_err(files)?;
            }
        }
        std::fs::copy(self.folder.join("state.json"), archive.join("state.json")).map_err(files)?;
        let start = start.unwrap_or(self.state.start);
        self.commit(State::new(start, now.max(at_ms)))
    }

    /// Saves `next` whole and only then takes it as the state.
    fn commit(&mut self, next: State) -> Result<(), String> {
        let bytes = serde_json::to_vec(&next).map_err(files)?;
        write_whole(&self.folder.join("state.json"), &bytes).map_err(files)?;
        self.state = next;
        Ok(())
    }

    fn settle(&self) -> Result<(), String> {
        for (name, line) in [
            ("trades.jsonl", &self.state.trade_line),
            ("equity.jsonl", &self.state.equity_line),
        ] {
            if let Some(line) = line {
                append_once(&self.folder.join(name), line).map_err(files)?;
            }
        }
        Ok(())
    }

    fn write_status(&self, state: &str, message: Option<&str>, now: i64) -> Result<(), String> {
        let s = &self.state;
        let open = s.position.as_ref().map(|p| Open {
            symbol: SYMBOL,
            side: "long",
            qty: decimal(p.qty, 8, 0),
            entry_price: money(mul_div(p.bought, SAT, p.bought_qty)),
            entry_ms: p.opened_ms,
            price: money(s.price),
            value_usdt: money(s.value()),
            bought_usdt: money(p.bought),
            fees_usdt: money(p.fees),
            result_usdt: money(s.value() + p.sold - p.bought - p.fees),
            reason: reason(s.votes),
        });
        let due = (now - DECIDE_AFTER_MS).div_euclid(DAY_MS) * DAY_MS - DAY_MS;
        let decided = s.candle_ms.unwrap_or(due - DAY_MS);
        let status = Status {
            robot: self.id.name(),
            version: "1",
            updated_ms: now,
            state,
            message,
            data_ms: s.price_ms,
            next_decision_ms: decided + 2 * DAY_MS + DECIDE_AFTER_MS,
            evidence: "unproven",
            wallet_usdt: money(s.wallet()),
            cash_usdt: money(s.cash),
            start_usdt: money(s.start),
            started_ms: s.started_ms,
            positions: open.into_iter().collect(),
        };
        let bytes = serde_json::to_vec(&status).map_err(files)?;
        write_whole(&self.folder.join("status.json"), &bytes).map_err(files)
    }
}

fn asked(folder: &Path) -> Result<Asked, String> {
    let bytes = match exec::read_regular(&folder.join("control.jsonl"), FILE_CAP) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Asked::default()),
        Err(e) => return Err(files(e)),
    };
    let mut asked = Asked::default();
    for line in String::from_utf8_lossy(&bytes).lines() {
        let Ok(line) = serde_json::from_str::<Line>(line) else {
            continue;
        };
        match line.action.as_str() {
            "pause" => asked.paused = true,
            "resume" => asked.paused = false,
            "reset" => {
                let start = line
                    .start_usdt
                    .and_then(|s| units(&s, 6))
                    .filter(|s| (1..=MOST_START).contains(s));
                asked.reset = Some((line.at_ms, start));
            }
            _ => {}
        }
    }
    Ok(asked)
}

/// Best bid and ask, in millionths of USDT.
async fn quote<H: HttpGet>(http: &H) -> Result<(i64, i64), String> {
    let (bid, ask) = binance::best_bid_ask(http, SYMBOL).await.map_err(|e| {
        eprintln!("robot: {e}");
        "Sem preço da Binance; tentando de novo."
    })?;
    match (units(&bid, 6), units(&ask, 6)) {
        (Some(bid), Some(ask)) if bid >= USDT && ask >= bid && ask <= MOST_PRICE => Ok((bid, ask)),
        _ => Err("A Binance enviou um preço impossível; nada foi negociado.".to_owned()),
    }
}

/// The closes of the daily candles ending with the one opened at `due`, without a hole.
async fn closes<H: HttpGet>(http: &H, due: i64, now: i64) -> Result<Vec<f64>, String> {
    let bars = binance::recent_daily_klines(http, SYMBOL, CANDLES, now - DECIDE_AFTER_MS)
        .await
        .map_err(|e| {
            eprintln!("robot: {e}");
            "Sem os candles diários da Binance; tentando de novo."
        })?;
    if bars.last().is_none_or(|bar| bar.open_time_ms != due) {
        return Err("Os candles da Binance estão atrasados; nada foi negociado.".to_owned());
    }
    if bars
        .windows(2)
        .any(|w| w[1].open_time_ms - w[0].open_time_ms != DAY_MS)
    {
        return Err("Falta um dia nos candles da Binance; nada foi negociado.".to_owned());
    }
    if bars.len() < MIN_CLOSES {
        let why = "A Binance enviou menos de 57 dias de candles; nada foi negociado.";
        return Err(why.to_owned());
    }
    bars.iter()
        .map(|bar| {
            let close = bar.close.parse::<f64>().ok();
            close.filter(|c| c.is_finite() && *c > 0.0).ok_or_else(|| {
                "A Binance enviou um preço impossível; nada foi negociado.".to_owned()
            })
        })
        .collect()
}

fn reason(votes: u8) -> String {
    let rose = match votes {
        0 => "Bitcoin não subiu em nenhum".to_owned(),
        n => format!("Bitcoin subiu em {n}"),
    };
    format!("{rose} dos 3 prazos (14, 28 e 56 dias)")
}

fn files(e: impl std::fmt::Display) -> String {
    format!("Não foi possível ler ou gravar os arquivos do robô: {e}")
}

/// A decimal text in units of 10^-`places`, dropping what is finer.
fn units(text: &str, places: u8) -> Option<i64> {
    let end = text.find('.').map_or(text.len(), |dot| {
        text.len().min(dot + 1 + usize::from(places))
    });
    let amount = Amount::from_decimal_str(text.get(..end)?, places).ok()?;
    i64::try_from(amount.0).ok()
}

/// `value` units of 10^-`places` as a decimal text with at least `keep` places.
fn decimal(value: i64, places: usize, keep: usize) -> String {
    let sign = if value < 0 { "-" } else { "" };
    let scale = 10u64.pow(places as u32);
    let (int, frac) = (value.unsigned_abs() / scale, value.unsigned_abs() % scale);
    let mut frac = format!("{frac:0places$}");
    while frac.len() > keep && frac.ends_with('0') {
        frac.pop();
    }
    let dot = if frac.is_empty() { "" } else { "." };
    format!("{sign}{int}{dot}{frac}")
}

fn money(micro: i64) -> String {
    decimal(micro, 6, 2)
}

/// `a * b / c`, rounded toward zero.
fn mul_div(a: i64, b: i64, c: i64) -> i64 {
    (i128::from(a) * i128::from(b) / i128::from(c)) as i64
}

/// `a / b` rounded up, for `a` and `b` above zero: costs and fees.
fn div_up(a: i128, b: i128) -> i64 {
    ((a + b - 1) / b) as i64
}

fn write_whole(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    let mut file = File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(tmp, path)
}

/// Appends `line` unless the file already ends with it.
fn append_once(path: &Path, line: &str) -> std::io::Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)?;
    let line = format!("{line}\n");
    let from = file.metadata()?.len().saturating_sub(line.len() as u64);
    file.seek(SeekFrom::Start(from))?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail)?;
    if tail == line.as_bytes() {
        return Ok(());
    }
    // A line cut by a crash is left alone, on its own line, for the readers to skip.
    if tail.last().is_some_and(|b| *b != b'\n') {
        file.write_all(b"\n")?;
    }
    file.write_all(line.as_bytes())?;
    file.sync_data()
}

#[cfg(test)]
#[path = "robot_tests.rs"]
mod tests;
