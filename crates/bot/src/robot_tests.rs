#![allow(clippy::unwrap_used)]

use collect::http::HttpResponse;
use serde_json::{Value, json};

use super::*;

/// The day of the first candle decided on, in days since 1970.
const DAY: i64 = 20_000;

/// Binance as the robot sees it: daily candles and the best bid and ask.
struct Market {
    candles: Vec<(i64, f64)>,
    bid: &'static str,
    ask: &'static str,
}

impl Market {
    /// Seventy days of steady rise ending with the candle of `day`: the rule holds it all.
    fn rising(day: i64) -> Self {
        let close = |i: i32| 40_000.0 * 1.001f64.powi(i);
        Market {
            candles: (0..70)
                .map(|i| (day - 69 + i64::from(i), close(i)))
                .collect(),
            bid: "50000.00000000",
            ask: "50010.00000000",
        }
    }

    /// The same, but the last close fell below all the others: the rule holds nothing.
    fn fallen(day: i64) -> Self {
        let mut market = Market::rising(day);
        market.candles.last_mut().unwrap().1 = 100.0;
        market
    }
}

impl HttpGet for Market {
    async fn get(&self, url: &str) -> collect::Result<HttpResponse> {
        let body = if url.contains("bookTicker") {
            json!({"symbol": SYMBOL, "bidPrice": self.bid, "askPrice": self.ask})
        } else {
            let rows = self.candles.iter().map(|(day, close)| {
                let (open, price) = (day * DAY_MS, format!("{close:.8}"));
                json!([
                    open,
                    price,
                    price,
                    price,
                    price,
                    "1",
                    open + DAY_MS - 1,
                    "1",
                    1
                ])
            });
            Value::Array(rows.collect())
        };
        Ok(HttpResponse {
            status: 200,
            body: body.to_string().into_bytes(),
        })
    }
}

/// One hour after the candle of `day` closed.
fn after(day: i64) -> i64 {
    (day + 1) * DAY_MS + 3_600_000
}

fn open(dir: &Path) -> Robot {
    Robot::open(RobotId::Trend, dir.to_path_buf(), after(DAY)).unwrap()
}

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap_or_default()
}

fn status(dir: &Path) -> Value {
    serde_json::from_str(&read(dir, "status.json")).unwrap()
}

fn lines(dir: &Path, name: &str) -> usize {
    read(dir, name).lines().count()
}

fn ask(dir: &Path, line: &str) {
    let path = dir.join("control.jsonl");
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(file, "{line}").unwrap();
}

#[tokio::test]
async fn a_late_start_fills_with_fees_and_never_decides_a_candle_twice() {
    let dir = tempfile::TempDir::new().unwrap();
    let dir = dir.path();
    let mut robot = open(dir);
    let late = after(DAY) + 14 * 3_600_000;
    robot.step(&Market::rising(DAY), late).await.unwrap();

    let first = status(dir);
    assert_eq!(first["state"], "waiting");
    assert_eq!(first["evidence"], "unproven");
    assert_eq!(first["cash_usdt"], "0.000238");
    assert_eq!(first["wallet_usdt"], "998.801238");
    assert_eq!(first["data_ms"], late);
    assert_eq!(first["next_decision_ms"], (DAY + 2) * DAY_MS + 60_000);
    let position = &first["positions"][0];
    assert_eq!(position["qty"], "0.01997602");
    assert_eq!(position["value_usdt"], "998.801");
    assert_eq!(position["bought_usdt"], "999.000761");
    assert_eq!(position["fees_usdt"], "0.999001");
    assert_eq!(position["result_usdt"], "-1.198762");
    assert_eq!(
        position["reason"],
        "Bitcoin subiu em 3 dos 3 prazos (14, 28 e 56 dias)"
    );

    robot
        .step(&Market::rising(DAY), late + 30_000)
        .await
        .unwrap();
    // The same after a restart.
    drop(robot);
    let mut robot = open(dir);
    robot
        .step(&Market::rising(DAY), late + 60_000)
        .await
        .unwrap();
    assert_eq!(lines(dir, "equity.jsonl"), 1);
    assert_eq!(status(dir)["cash_usdt"], "0.000238");
    assert!(!dir.join("trades.jsonl").exists() || lines(dir, "trades.jsonl") == 0);
}

#[tokio::test]
async fn a_crash_after_a_decision_neither_loses_nor_repeats_it() {
    let dir = tempfile::TempDir::new().unwrap();
    let dir = dir.path();
    let mut robot = open(dir);
    robot.step(&Market::rising(DAY), after(DAY)).await.unwrap();

    // The trade is written and the status cannot be.
    std::fs::remove_file(dir.join("status.json")).unwrap();
    std::fs::create_dir(dir.join("status.json")).unwrap();
    let fallen = Market::fallen(DAY + 1);
    robot.step(&fallen, after(DAY + 1)).await.unwrap_err();
    assert_eq!(lines(dir, "trades.jsonl"), 1);
    std::fs::remove_dir(dir.join("status.json")).unwrap();
    drop(robot);
    let mut robot = open(dir);
    robot.step(&fallen, after(DAY + 1) + 30_000).await.unwrap();
    assert_eq!(lines(dir, "trades.jsonl"), 1);
    assert_eq!(lines(dir, "equity.jsonl"), 2);
    assert_eq!(status(dir)["positions"], json!([]));

    // The decision is saved and its trade line cannot be appended.
    robot
        .step(&Market::rising(DAY + 2), after(DAY + 2))
        .await
        .unwrap();
    std::fs::rename(dir.join("trades.jsonl"), dir.join("aside")).unwrap();
    std::fs::create_dir(dir.join("trades.jsonl")).unwrap();
    let fallen = Market::fallen(DAY + 3);
    robot.step(&fallen, after(DAY + 3)).await.unwrap_err();
    std::fs::remove_dir(dir.join("trades.jsonl")).unwrap();
    std::fs::rename(dir.join("aside"), dir.join("trades.jsonl")).unwrap();
    drop(robot);
    let mut robot = open(dir);
    robot.step(&fallen, after(DAY + 3) + 30_000).await.unwrap();
    robot.step(&fallen, after(DAY + 3) + 60_000).await.unwrap();
    assert_eq!(lines(dir, "trades.jsonl"), 2);
    assert_eq!(lines(dir, "equity.jsonl"), 4);
}

#[tokio::test]
async fn bad_data_trades_nothing_and_waits_longer_each_time() {
    let dir = tempfile::TempDir::new().unwrap();
    let dir = dir.path();
    let mut robot = open(dir);

    let mut hole = Market::rising(DAY);
    hole.candles.remove(40);
    let mut zero = Market::rising(DAY);
    zero.bid = "0.00000000";
    let mut free = Market::rising(DAY);
    free.candles[50].1 = 0.0;
    let mut short = Market::rising(DAY);
    short.candles.drain(..20);
    let old = Market::rising(DAY - 1);
    let mut huge = Market::rising(DAY);
    huge.ask = "9000000000000.00000000";
    let cases = [
        (hole, "Falta um dia"),
        (zero, "preço impossível"),
        (free, "preço impossível"),
        (short, "menos de 57 dias"),
        (old, "atrasados"),
        (huge, "preço impossível"),
    ];
    let mut waits = Vec::new();
    for (market, expected) in &cases {
        waits.push(robot.cycle(market, after(DAY)).await.as_secs());
        let shown = status(dir);
        assert_eq!(shown["state"], "error");
        let message = shown["message"].as_str().unwrap();
        assert!(message.contains(expected), "{message}");
        assert_eq!(shown["wallet_usdt"], "1000.00");
    }
    assert_eq!(waits, [30, 60, 120, 240, 300, 300]);
    assert!(!dir.join("equity.jsonl").exists());

    let wait = robot.cycle(&Market::rising(DAY), after(DAY)).await;
    assert_eq!(wait, REFRESH);
    assert_eq!(status(dir)["message"], Value::Null);
}

#[tokio::test]
async fn pause_stops_buying_and_not_selling() {
    let dir = tempfile::TempDir::new().unwrap();
    let dir = dir.path();
    let mut robot = open(dir);
    robot.step(&Market::rising(DAY), after(DAY)).await.unwrap();

    ask(dir, r#"{"action":"pause","at_ms":1,"start_usdt":null}"#);
    robot
        .step(&Market::fallen(DAY + 1), after(DAY + 1))
        .await
        .unwrap();
    assert_eq!(lines(dir, "trades.jsonl"), 1);
    robot
        .step(&Market::rising(DAY + 2), after(DAY + 2))
        .await
        .unwrap();
    assert_eq!(status(dir)["state"], "paused");
    assert_eq!(status(dir)["positions"], json!([]));

    ask(dir, r#"{"action":"resume","at_ms":2,"start_usdt":null}"#);
    robot
        .step(&Market::rising(DAY + 3), after(DAY + 3))
        .await
        .unwrap();
    assert_eq!(status(dir)["state"], "waiting");
    assert_eq!(status(dir)["positions"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn reset_closes_archives_and_starts_again() {
    let dir = tempfile::TempDir::new().unwrap();
    let dir = dir.path();
    let mut robot = open(dir);
    robot.step(&Market::rising(DAY), after(DAY)).await.unwrap();

    let at = after(DAY) + 1_000;
    let line = format!(r#"{{"action":"reset","at_ms":{at},"start_usdt":"500.00"}}"#);
    ask(dir, &line);
    robot.step(&Market::rising(DAY), at + 500).await.unwrap();

    let archive = dir.join("archive").join(at.to_string());
    assert!(read(&archive, "trades.jsonl").contains(RESET_REASON));
    assert_eq!(lines(&archive, "trades.jsonl"), 1);
    assert_eq!(lines(&archive, "equity.jsonl"), 1);
    assert!(archive.join("status.json").exists() && archive.join("state.json").exists());
    let fresh = status(dir);
    assert_eq!(fresh["start_usdt"], "500.00");
    assert_eq!(fresh["started_ms"], at + 500);
    assert_eq!(fresh["positions"].as_array().unwrap().len(), 1);
    assert!(!dir.join("trades.jsonl").exists());
    assert_eq!(lines(dir, "equity.jsonl"), 1);
    assert!(dir.join("control.jsonl").exists());

    // The same line does not reset twice.
    robot.step(&Market::rising(DAY), at + 30_000).await.unwrap();
    assert_eq!(lines(dir, "equity.jsonl"), 1);
    assert_eq!(std::fs::read_dir(dir.join("archive")).unwrap().count(), 1);

    // Asked before the robot ever started.
    let new = tempfile::TempDir::new().unwrap();
    ask(new.path(), &line);
    assert_eq!(open(new.path()).state.cash, 500 * USDT);
}

/// The app reads these same files in its own test (`crates/app/src/robots.rs`).
#[tokio::test]
async fn writes_the_files_the_app_reads() {
    let dir = tempfile::TempDir::new().unwrap();
    let dir = dir.path();
    let mut robot = open(dir);
    for (day, market) in [
        (DAY, Market::rising(DAY)),
        (DAY + 1, Market::fallen(DAY + 1)),
        (DAY + 2, Market::rising(DAY + 2)),
    ] {
        robot.step(&market, after(day)).await.unwrap();
    }
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/robot_trend");
    for name in ["status.json", "trades.jsonl", "equity.jsonl"] {
        assert_eq!(
            read(dir, name).trim_end(),
            read(&fixtures, name).trim_end(),
            "{name}"
        );
    }
}

#[test]
fn decimal_texts_keep_the_money_exact() {
    assert_eq!(units("91000.10000000", 6), Some(91_000_100_000));
    assert_eq!(units("0.00000001", 6), Some(0));
    assert_eq!(units("-1", 6), None);
    assert_eq!(units("", 6), None);
    assert_eq!(money(-1_198_762), "-1.198762");
    assert_eq!(money(1_000 * USDT), "1000.00");
    assert_eq!(decimal(1_997_602, 8, 0), "0.01997602");
    assert_eq!(decimal(SAT, 8, 0), "1");
}
