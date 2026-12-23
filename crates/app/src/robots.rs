//! The robots the window knows, what a candle robot writes in its folder and the figures
//! taken from it. The one file written here is `control.jsonl`. Paper money only.

use std::io::ErrorKind;
use std::path::Path;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::health::Service;
use crate::wallet;

#[derive(Debug, PartialEq, Eq)]
pub struct Robot {
    pub id: &'static str,
    pub name: &'static str,
    pub unit: &'static str,
}

/// `new-coins` writes where the bot always did; the others are candle robots, each with a
/// folder under `<data>/robots/`.
pub static ROBOTS: [Robot; 4] = [
    Robot {
        id: "new-coins",
        name: "Moedas novas",
        unit: crate::system::PAPER_UNIT,
    },
    Robot {
        id: "trend",
        name: "Tendência do Bitcoin",
        unit: "cryptobot-robot@trend.service",
    },
    Robot {
        id: "learner",
        name: "Todas as estratégias",
        unit: "cryptobot-robot@learner.service",
    },
    Robot {
        id: "daytrade",
        name: "Day trade",
        unit: "cryptobot-robot@daytrade.service",
    },
];

impl Robot {
    pub fn is_new_coins(&self) -> bool {
        self.id == ROBOTS[0].id
    }

    /// Where it is in `ROBOTS`.
    pub fn index(&self) -> usize {
        ROBOTS.iter().position(|r| r == self).unwrap_or(0)
    }
}

/// `status.json` of 30 positions is a few KB.
const STATUS_CAP: u64 = 1 << 20;
/// Of a longer list only the end is read: some ten thousand lines.
const LINES_CAP: u64 = 4 << 20;
const CONTROL_CAP: u64 = 16 * 1024;
/// No line of these files is near this.
const LINE_CAP: usize = 4096;
const POSITIONS_CAP: usize = 500;
/// Characters kept of a text a robot wrote.
const TEXT_CAP: usize = 200;
pub const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// USDT in millionths, from a decimal string.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Usdt(pub i64);

impl TryFrom<String> for Usdt {
    type Error = String;

    /// Up to a trillion, signed; digits past the sixth decimal are dropped.
    fn try_from(text: String) -> Result<Self, String> {
        let bad = || "not an amount".to_owned();
        let (sign, plain) = match text.strip_prefix('-') {
            Some(plain) => (-1, plain),
            None => (1, text.as_str()),
        };
        let (whole, fraction) = match plain.split_once('.') {
            Some((whole, fraction)) => (whole, fraction),
            None => (plain, "0"),
        };
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if !digits(whole) || !digits(fraction) || whole.len() > 12 {
            return Err(bad());
        }
        let millionths = fraction.chars().chain("000000".chars()).take(6);
        let micro: String = whole.chars().chain(millionths).collect();
        let micro: i64 = micro.parse().map_err(|_| bad())?;
        Ok(Self(sign * micro))
    }
}

impl Usdt {
    /// `1000.50`, as the files have it.
    pub fn written(self) -> String {
        let sign = if self.0 < 0 { "-" } else { "" };
        let micro = self.0.unsigned_abs();
        let fraction = format!("{:06}", micro % 1_000_000);
        let fraction = fraction.trim_end_matches('0');
        format!("{sign}{}.{fraction:0<2}", micro / 1_000_000)
    }
}

/// A price or a quantity, kept as written.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(try_from = "String")]
pub struct Figure(pub String);

impl TryFrom<String> for Figure {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let number = (1..=24).contains(&text.len())
            && text.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            && text.bytes().filter(|b| *b == b'.').count() <= 1;
        number
            .then_some(Self(text))
            .ok_or_else(|| "not a number".to_owned())
    }
}

/// A text for the screen, cut at `TEXT_CAP`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(from = "String")]
pub struct Text(pub String);

impl From<String> for Text {
    fn from(mut text: String) -> Self {
        if let Some((end, _)) = text.char_indices().nth(TEXT_CAP) {
            text.truncate(end);
        }
        Self(text)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(from = "String")]
pub enum Evidence {
    #[default]
    Unproven,
    Rejected,
    Passed,
}

impl From<String> for Evidence {
    /// Anything it does not say clearly is not proven.
    fn from(word: String) -> Self {
        match word.as_str() {
            "rejected" => Self::Rejected,
            "passed" => Self::Passed,
            _ => Self::Unproven,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Position {
    pub symbol: Text,
    pub side: Text,
    pub qty: Figure,
    pub entry_price: Figure,
    pub entry_ms: i64,
    pub price: Figure,
    pub value_usdt: Usdt,
    /// Everything bought for the open position, including the part already sold.
    #[serde(default)]
    pub bought_usdt: Usdt,
    pub fees_usdt: Usdt,
    pub result_usdt: Usdt,
    pub reason: Text,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Status {
    pub state: Text,
    pub message: Option<Text>,
    pub data_ms: i64,
    pub next_decision_ms: i64,
    pub evidence: Evidence,
    pub wallet_usdt: Usdt,
    pub cash_usdt: Usdt,
    pub start_usdt: Usdt,
    pub started_ms: i64,
    pub positions: Vec<Position>,
}

/// A line of `trades.jsonl`: a position that reached zero.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Trade {
    pub symbol: Text,
    pub side: Text,
    pub opened_ms: i64,
    pub closed_ms: i64,
    pub value_usdt: Usdt,
    pub entry_price: Figure,
    pub exit_price: Figure,
    pub fees_usdt: Usdt,
    /// After fees.
    pub result_usdt: Usdt,
    pub reason_in: Text,
    pub reason_out: Text,
}

/// A line of `equity.jsonl`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
pub struct Point {
    pub at_ms: i64,
    pub wallet_usdt: Usdt,
    pub held_usdt: Usdt,
}

#[derive(Deserialize)]
struct Asked {
    at_ms: i64,
    action: String,
}

/// What a candle robot's folder says. A missing file leaves its part empty.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Data {
    pub status: Option<Status>,
    /// Oldest first.
    pub trades: Vec<Trade>,
    /// Older trades were left out of the reading.
    pub trades_cut: bool,
    pub equity: Vec<Point>,
    /// The last of pause and resume asked for was pause.
    pub pause_asked: bool,
    /// A reset asked for after the current start, not yet done.
    pub reset_asked: Option<i64>,
    /// A file that is there and cannot be read.
    pub error: Option<String>,
}

pub fn read(folder: &Path) -> Data {
    let mut data = Data::default();
    let mut unreadable = Vec::new();
    match exec::read_regular(&folder.join("status.json"), STATUS_CAP) {
        // Replaced whole, so it is read whole or not at all.
        Ok(bytes) => match serde_json::from_slice::<Status>(&bytes) {
            Ok(mut status) => {
                status.positions.truncate(POSITIONS_CAP);
                data.status = Some(status);
            }
            Err(e) => unreadable.push(format!("status.json: {e}")),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => unreadable.push(format!("status.json: {e}")),
    }
    // shortcut: parsed again at every reading; keep it by size and time if a list grows
    // past some hundred KB.
    match lines(&folder.join("trades.jsonl"), LINES_CAP) {
        Ok((trades, cut)) => (data.trades, data.trades_cut) = (trades, cut),
        Err(e) => unreadable.push(format!("trades.jsonl: {e}")),
    }
    match lines(&folder.join("equity.jsonl"), LINES_CAP) {
        Ok((equity, _)) => data.equity = equity,
        Err(e) => unreadable.push(format!("equity.jsonl: {e}")),
    }
    match lines::<Asked>(&folder.join("control.jsonl"), CONTROL_CAP) {
        Ok((asked, _)) => {
            let last = |actions: &[&str]| {
                let mut newest = asked.iter().rev();
                newest.find(|a| actions.contains(&a.action.as_str()))
            };
            data.pause_asked = last(&["pause", "resume"]).is_some_and(|a| a.action == "pause");
            let started = data.status.as_ref().map(|s| s.started_ms);
            data.reset_asked = last(&["reset"])
                .map(|a| a.at_ms)
                .filter(|at| started.is_none_or(|started| *at > started));
        }
        Err(e) => unreadable.push(format!("control.jsonl: {e}")),
    }
    data.error = unreadable.into_iter().next();
    data
}

/// The lines of `path` that parse, and whether older ones were left out of the reading.
fn lines<T: DeserializeOwned>(path: &Path, cap: u64) -> std::io::Result<(Vec<T>, bool)> {
    match wallet::tail(path, cap) {
        Ok((text, cut)) => {
            let lines = text.lines().filter(|line| line.len() <= LINE_CAP);
            let parsed = lines.filter_map(|line| serde_json::from_str(line).ok());
            Ok((parsed.collect(), cut))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok((Vec::new(), false)),
        Err(e) => Err(e),
    }
}

/// What a reading of the machine says of the robots, in the order of `ROBOTS`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reading {
    pub services: [Option<Service>; 4],
    /// Empty for `new-coins`, whose run is read as it always was.
    pub data: [Data; 4],
    /// The newest BNB price in USDT, when a candle robot has amounts to convert.
    pub bnb: Option<f64>,
}

/// What the user asks of a candle robot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Pause,
    Resume,
    Reset(Usdt),
}

/// Adds `command` to the `control.jsonl` in `folder`.
pub fn ask(folder: &Path, at_ms: i64, command: Command) -> std::io::Result<()> {
    let (action, start) = match command {
        Command::Pause => ("pause", None),
        Command::Resume => ("resume", None),
        Command::Reset(start) => ("reset", Some(start.written())),
    };
    let line = json!({"at_ms": at_ms, "action": action, "start_usdt": start});
    wallet::append_line(folder, "control.jsonl", &line.to_string())
}

/// The result since the day (UTC, as the robot's candles) began; `None` when the files do
/// not say what the wallet held then.
pub fn today(data: &Data, now_ms: i64) -> Option<i64> {
    let status = data.status.as_ref()?;
    let day = now_ms - now_ms.rem_euclid(DAY_MS);
    let held = data.equity.iter().rev().find(|p| p.at_ms < day);
    let held = held
        .map(|p| p.wallet_usdt)
        .or_else(|| (status.started_ms >= day).then_some(status.start_usdt))?;
    Some(status.wallet_usdt.0.saturating_sub(held.0))
}

/// The largest fall from a peak, as (amount lost, the peak it fell from).
pub fn worst_fall(values: impl Iterator<Item = i128>) -> Option<(i128, i128)> {
    let mut peak = i128::MIN;
    let mut worst: Option<(i128, i128)> = None;
    for value in values {
        peak = peak.max(value);
        let fall = peak.saturating_sub(value);
        // Larger shares compared without dividing.
        let worse = worst.is_none_or(|(f, p)| fall.saturating_mul(p) > f.saturating_mul(peak));
        if worse && peak > 0 {
            worst = Some((fall, peak));
        }
    }
    worst
}

/// The summary above the list of trades; amounts in millionths of USDT.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub average: Option<i128>,
    /// Every fee, and what the trades that gained before fees gained before them.
    pub fees: i128,
    pub gross_gain: i128,
    pub average_gain: Option<i128>,
    pub average_loss: Option<i128>,
    /// Most losing trades one after the other.
    pub losing_streak: usize,
    /// Only with more than five trades.
    pub without_best_five: Option<i128>,
}

pub fn summary(trades: &[Trade]) -> Summary {
    let mut results: Vec<i128> = trades.iter().map(|t| t.result_usdt.0.into()).collect();
    if results.is_empty() {
        return Summary::default();
    }
    let total: i128 = results.iter().sum();
    let mean = |values: Vec<i128>| {
        let count = values.len() as i128;
        (count > 0).then(|| values.iter().sum::<i128>() / count)
    };
    let fees = trades.iter().map(|t| i128::from(t.fees_usdt.0)).sum();
    let before_fees = trades
        .iter()
        .map(|t| i128::from(t.result_usdt.0) + i128::from(t.fees_usdt.0));
    let mut streak = 0;
    let mut losing_streak = 0;
    for result in &results {
        streak = if *result < 0 { streak + 1 } else { 0 };
        losing_streak = losing_streak.max(streak);
    }
    let mut summary = Summary {
        average: mean(results.clone()),
        fees,
        gross_gain: before_fees.map(|v| v.max(0)).sum(),
        average_gain: mean(results.iter().copied().filter(|r| *r > 0).collect()),
        average_loss: mean(results.iter().copied().filter(|r| *r < 0).collect()),
        losing_streak,
        without_best_five: None,
    };
    if results.len() > 5 {
        results.sort_unstable_by(|a, b| b.cmp(a));
        summary.without_best_five = Some(total - results.iter().take(5).sum::<i128>());
    }
    summary
}

#[cfg(test)]
pub mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const M: i64 = 1_000_000;

    pub const STATUS: &str = r#"{"robot":"trend","version":"1","updated_ms":1798020000000,
        "state":"waiting","message":null,"data_ms":1798012800000,
        "next_decision_ms":1798070400000,"evidence":"unproven","wallet_usdt":"1012.40",
        "cash_usdt":"400.00","start_usdt":"1000.00","started_ms":1795000000000,
        "positions":[{"symbol":"BTCUSDT","side":"long","qty":"0.0011",
        "entry_price":"91000.1","entry_ms":1797900000000,"price":"92100.0",
        "value_usdt":"101.31","bought_usdt":"100.10","fees_usdt":"0.16","result_usdt":"1.05",
        "reason":"subiu em 3 de 3 prazos"}]}"#;

    pub fn trade_line(closed_ms: i64, result: &str, fees: &str) -> String {
        format!(
            r#"{{"symbol":"ETHUSDT","side":"long","opened_ms":{},"closed_ms":{closed_ms},"value_usdt":"33.10","entry_price":"3010.2","exit_price":"3120.9","fees_usdt":"{fees}","result_usdt":"{result}","reason_in":"subiu","reason_out":"deixou de subir"}}"#,
            closed_ms - DAY_MS
        )
    }

    fn write(folder: &Path, file: &str, text: &str) {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join(file), text).unwrap();
    }

    #[test]
    fn reads_the_files_the_trend_robot_writes() {
        // Written by the robot's own test (`crates/bot/src/robot_tests.rs`).
        let data = read(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../bot/tests/fixtures/robot_trend"),
        );
        assert_eq!(data.error, None);
        let status = data.status.unwrap();
        assert_eq!(
            (status.positions.len(), status.started_ms),
            (1, 1_728_090_000_000)
        );
        assert_eq!((data.trades.len(), data.equity.len()), (1, 3));
    }

    #[test]
    fn amounts_are_exact_and_absurd_ones_are_refused() {
        let micro = |text: &str| Usdt::try_from(text.to_owned()).map(|u| u.0);
        assert_eq!(micro("1012.40"), Ok(1_012_400_000));
        assert_eq!(micro("-1.05"), Ok(-1_050_000));
        assert_eq!(micro("7"), Ok(7 * M));
        assert_eq!(micro("0.1234567"), Ok(123_456));
        for bad in [
            "",
            "-",
            "1e99",
            "1,5",
            "1.2.3",
            "NaN",
            " 1",
            "1.",
            "9999999999999",
        ] {
            assert!(micro(bad).is_err(), "{bad}");
        }
        assert_eq!(Usdt(1_000 * M).written(), "1000.00");
        assert_eq!(Usdt(1_000_500_000).written(), "1000.50");
        assert_eq!(Usdt(-1_050_000).written(), "-1.05");
    }

    #[test]
    fn a_folder_reads_as_written_and_a_missing_file_is_not_an_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let folder = dir.path().join("trend");
        assert_eq!(read(&folder), Data::default());

        write(&folder, "status.json", STATUS);
        write(
            &folder,
            "trades.jsonl",
            &(trade_line(1_797_000_000_000, "1.09", "0.11") + "\n"),
        );
        write(
            &folder,
            "equity.jsonl",
            "{\"at_ms\":1797984000000,\"wallet_usdt\":\"1010.00\",\"held_usdt\":\"998.10\"}\n",
        );
        let data = read(&folder);

        assert_eq!(data.error, None);
        let status = data.status.unwrap();
        assert_eq!(status.wallet_usdt, Usdt(1_012_400_000));
        assert_eq!(status.positions[0].symbol.0, "BTCUSDT");
        assert_eq!(status.positions[0].price.0, "92100.0");
        assert_eq!(data.trades[0].result_usdt, Usdt(1_090_000));
        assert_eq!(data.equity[0].held_usdt, Usdt(998_100_000));
        assert!(!data.pause_asked && data.reset_asked.is_none() && !data.trades_cut);
    }

    #[test]
    fn a_line_cut_short_or_wrong_is_skipped_and_a_broken_status_is_said() {
        let dir = tempfile::TempDir::new().unwrap();
        let folder = dir.path();
        let good = trade_line(1_797_000_000_000, "1.09", "0.11");
        let bad = good.replace("\"1.09\"", "\"muito\"");
        let cut = &good[..good.len() / 2];
        write(
            folder,
            "trades.jsonl",
            &format!("{good}\n{bad}\n\n{good}\n{cut}"),
        );
        write(folder, "equity.jsonl", "{\"at_ms\":1,\"wallet_u");
        write(folder, "status.json", &STATUS[..40]);

        let data = read(folder);

        assert_eq!(data.trades.len(), 2);
        assert!(data.equity.is_empty());
        assert_eq!(data.status, None);
        assert!(data.error.unwrap().contains("status.json"));
    }

    #[test]
    fn hostile_sizes_are_bounded() {
        let dir = tempfile::TempDir::new().unwrap();
        let folder = dir.path();
        // A status too long to be one.
        write(folder, "status.json", &" ".repeat(2 << 20));
        // A list longer than what is read: the newest lines are kept.
        let line = trade_line(1_797_000_000_000, "1.00", "0.10") + "\n";
        let long = "x".repeat(2 * LINE_CAP);
        let huge = line.replace("subiu", &long);
        let many = line.repeat((LINES_CAP as usize) / line.len() + 10);
        let last = trade_line(1_797_100_000_000, "2.00", "0.10");
        write(folder, "trades.jsonl", &format!("{many}{huge}{last}\n"));

        let data = read(folder);

        assert!(data.status.is_none() && data.error.is_some());
        assert!(data.trades_cut);
        assert_eq!(data.trades.last().unwrap().result_usdt, Usdt(2 * M));
        assert!(data.trades.iter().all(|t| t.reason_in.0 == "subiu"));

        // Long texts are cut, and positions past any robot's are dropped.
        let text = STATUS.replace("subiu em 3 de 3 prazos", &"é".repeat(5_000));
        let start = text.find(r#"[{"symbol""#).unwrap() + 1;
        let end = text.rfind(']').unwrap();
        let positions = vec![&text[start..end]; POSITIONS_CAP + 3].join(",");
        let text = format!("{}{positions}{}", &text[..start], &text[end..]);
        assert!((text.len() as u64) < STATUS_CAP * 8);
        let small = text.replace(&"é".repeat(5_000), &"é".repeat(400));
        write(folder, "status.json", &small);
        let status = read(folder).status.unwrap();
        assert_eq!(status.positions.len(), POSITIONS_CAP);
        assert_eq!(status.positions[0].reason.0.chars().count(), TEXT_CAP);

        // A price that is not a number is not shown as one.
        let odd = STATUS.replace("\"91000.1\"", "\"91000.1<script>\"");
        write(folder, "status.json", &odd);
        assert!(read(folder).status.is_none());
    }

    #[test]
    fn what_is_asked_of_a_robot_is_appended_and_read_back() {
        let dir = tempfile::TempDir::new().unwrap();
        let folder = dir.path().join("robots/trend");

        ask(&folder, 5, Command::Pause).unwrap();
        assert!(read(&folder).pause_asked);
        ask(&folder, 6, Command::Resume).unwrap();
        ask(&folder, 7, Command::Reset(Usdt(500 * M))).unwrap();

        assert_eq!(
            std::fs::read_to_string(folder.join("control.jsonl")).unwrap(),
            "{\"action\":\"pause\",\"at_ms\":5,\"start_usdt\":null}\n\
             {\"action\":\"resume\",\"at_ms\":6,\"start_usdt\":null}\n\
             {\"action\":\"reset\",\"at_ms\":7,\"start_usdt\":\"500.00\"}\n"
        );
        let data = read(&folder);
        assert!(!data.pause_asked);
        assert_eq!(data.reset_asked, Some(7));
        // Once the robot started again, the reset is no longer waited for.
        write(&folder, "status.json", STATUS);
        assert_eq!(read(&folder).reset_asked, None);
    }

    #[test]
    fn a_control_file_cut_short_or_that_is_no_file_is_handled() {
        let dir = tempfile::TempDir::new().unwrap();
        let folder = dir.path().join("trend");
        write(&folder, "control.jsonl", "{\"at_ms\":1,\"act");

        ask(&folder, 5, Command::Pause).unwrap();
        assert!(read(&folder).pause_asked);

        let linked = dir.path().join("linked");
        std::fs::create_dir_all(&linked).unwrap();
        let elsewhere = dir.path().join("elsewhere");
        std::os::unix::fs::symlink(&elsewhere, linked.join("control.jsonl")).unwrap();
        assert!(ask(&linked, 5, Command::Pause).is_err());
        assert!(!elsewhere.exists());
    }

    #[test]
    fn today_counts_from_what_the_wallet_held_when_the_day_began() {
        let day = 1_798_000_000_000 / DAY_MS * DAY_MS;
        let point = |at_ms, wallet| Point {
            at_ms,
            wallet_usdt: Usdt(wallet * M),
            held_usdt: Usdt(0),
        };
        let mut data = Data {
            status: Some(Status {
                wallet_usdt: Usdt(1_030 * M),
                start_usdt: Usdt(1_000 * M),
                started_ms: day - 3 * DAY_MS,
                ..Status::default()
            }),
            equity: vec![point(day - 2 * DAY_MS, 990), point(day - 1, 1_010)],
            ..Data::default()
        };
        assert_eq!(today(&data, day + 5), Some(20 * M));
        // Started today: from the starting value.
        data.equity = vec![point(day + 1, 1_010)];
        data.status.as_mut().unwrap().started_ms = day + 1;
        assert_eq!(today(&data, day + 5), Some(30 * M));
        // Started earlier and nothing says what it held: unknown.
        data.status.as_mut().unwrap().started_ms = day - DAY_MS;
        assert_eq!(today(&data, day + 5), None);
        assert_eq!(today(&Data::default(), day), None);
    }

    #[test]
    fn the_worst_fall_is_the_largest_share_lost_from_a_peak() {
        let values = [100, 90, 200, 150, 160].into_iter();
        assert_eq!(worst_fall(values), Some((50, 200)));
        assert_eq!(worst_fall([100, 120].into_iter()), Some((0, 100)));
        assert_eq!(worst_fall(std::iter::empty()), None);
    }

    #[test]
    fn the_summary_of_the_trades() {
        let trade = |result: i64, fees: i64| Trade {
            result_usdt: Usdt(result * M),
            fees_usdt: Usdt(fees * M),
            ..Trade::default()
        };
        let trades: Vec<Trade> = [5, -2, -3, 8, -1, 4, 6]
            .into_iter()
            .map(|r| trade(r, 1))
            .collect();

        let s = summary(&trades);

        assert_eq!(s.average, Some(17 * i128::from(M) / 7));
        // Before fees: 6, 9, 5, 7 gained; -2 gained nothing and -1 and 0 did not.
        assert_eq!(
            (s.fees, s.gross_gain),
            (7 * i128::from(M), 27 * i128::from(M))
        );
        assert_eq!(s.average_gain, Some(23 * i128::from(M) / 4));
        assert_eq!(s.average_loss, Some(-2 * i128::from(M)));
        assert_eq!(s.losing_streak, 2);
        // 17 less 8, 6, 5, 4 and -1.
        assert_eq!(s.without_best_five, Some(-5 * i128::from(M)));
        assert_eq!(summary(&trades[..5]).without_best_five, None);
        assert_eq!(summary(&[]), Summary::default());
    }
}
