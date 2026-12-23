//! The paper wallet: `<data-dir>/paper/wallet.jsonl`, append-only, the last valid line wins.
//! It is the window's own book: the bot neither reads it nor checks it before buying.

use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::audit::{Ledger, RealLog};
use crate::money::{self, Amounts, Currency, Prices, Start};

const FILE: &str = "wallet.jsonl";
/// Only the end of the file is read: a line is under 100 bytes.
const TAIL_BYTES: u64 = 16 * 1024;
const WEI_PER_BNB: u128 = 1_000_000_000_000_000_000;
/// More than any paper wallet, and far from overflowing a sum.
const MAX_WEI: u128 = 1_000_000 * WEI_PER_BNB;
/// The starting value while the file says nothing: 0.1 BNB.
pub const DEFAULT_WEI: u128 = WEI_PER_BNB / 10;

/// What the wallet started with, and from when it counts; 0 is the whole run.
///
/// shortcut: kept in BNB, so a value typed in USDT reads differently after a reset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wallet {
    pub initial_wei: u128,
    pub since_ms: i64,
}

impl Default for Wallet {
    fn default() -> Self {
        Self {
            initial_wei: DEFAULT_WEI,
            since_ms: 0,
        }
    }
}

/// What the file says.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stored {
    pub wallet: Wallet,
    /// What "Desfazer" brings back; `None` when nothing was ever changed.
    pub previous: Option<Wallet>,
    /// Why the file could not be read; the default stands in.
    pub error: Option<String>,
}

fn parse(line: &str) -> Option<Wallet> {
    let v: Value = serde_json::from_str(line).ok()?;
    v["at_ms"].as_i64()?;
    let initial_wei = v["initial_wei"].as_str()?.parse::<u128>().ok()?;
    let since_ms = v["since_ms"].as_i64()?;
    (initial_wei > 0 && initial_wei <= MAX_WEI && since_ms >= 0).then_some(Wallet {
        initial_wei,
        since_ms,
    })
}

/// The last `cap` bytes of a regular file, and whether something before them was left out.
pub fn tail(path: &Path, cap: u64) -> std::io::Result<(String, bool)> {
    let mut file = exec::open_regular(path)?;
    let from = file.metadata()?.len().saturating_sub(cap);
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(cap).read_to_end(&mut bytes)?;
    Ok((String::from_utf8_lossy(&bytes).into_owned(), from > 0))
}

/// The wallet in `paper`. A damaged line is passed over for the valid one before it.
pub fn read(paper: &Path) -> Stored {
    let text = match tail(&paper.join(FILE), TAIL_BYTES) {
        Ok((text, _)) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Stored::default(),
        Err(e) => {
            return Stored {
                error: Some(e.to_string()),
                ..Stored::default()
            };
        }
    };
    let mut lines = text.lines().rev().filter_map(parse);
    let Some(wallet) = lines.next() else {
        return Stored::default();
    };
    // Before the first line there was the default.
    let previous = Some(lines.next().unwrap_or_default());
    Stored {
        wallet,
        previous,
        error: None,
    }
}

/// Adds `wallet` as the current one. Nothing earlier is changed.
pub fn append(paper: &Path, at_ms: i64, wallet: Wallet) -> std::io::Result<()> {
    let line = json!({"at_ms": at_ms, "initial_wei": wallet.initial_wei.to_string(),
        "since_ms": wallet.since_ms});
    append_line(paper, FILE, &line.to_string())
}

/// Adds one line to `name` in `folder`, creating both.
pub fn append_line(folder: &Path, name: &str, line: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        // Not through a link, and a pipe with nobody reading fails instead of waiting.
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(folder.join(name))?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        let why = format!("{name} is not a regular file");
        return Err(std::io::Error::other(why));
    }
    let mut line = format!("{line}\n");
    // A line cut short by a crash must not swallow this one.
    if meta.len() > 0 {
        let mut last = [0u8];
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
        if last != *b"\n" {
            line.insert(0, '\n');
        }
    }
    file.write_all(line.as_bytes())
}

/// What the user typed as a starting value, in wei, with integers only. In USDT it is
/// converted at `price`, the BNB price of the wallet's start.
pub fn parse_amount(text: &str, currency: Currency, price: Option<f64>) -> Result<u128, String> {
    let (decimals, example) = match currency {
        Currency::Bnb => (18, "0,1"),
        Currency::Usdt => (6, "50,00"),
    };
    let name = currency.name();
    let bad = || format!("digite um valor em {name}, como {example} (sem separador de milhar)");
    let text = text.trim();
    let (whole, fraction) = text.split_once([',', '.']).unwrap_or((text, "0"));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(whole) || !digits(fraction) {
        return Err(bad());
    }
    let fraction = fraction.trim_end_matches('0');
    if fraction.len() > decimals as usize {
        return Err(format!("{name} tem no máximo {decimals} casas decimais"));
    }
    let too_big = || "valor grande demais".to_owned();
    let scale = 10u128.pow(decimals);
    let fraction = format!("{fraction:0<width$}", width = decimals as usize);
    let units = whole
        .parse::<u128>()
        .ok()
        .and_then(|w| w.checked_mul(scale))
        .zip(fraction.parse::<u128>().ok())
        .and_then(|(w, f)| w.checked_add(f))
        .ok_or_else(too_big)?;
    let wei = match currency {
        Currency::Bnb => units,
        Currency::Usdt => {
            let price = price
                .map(|p| (p * 1e6).round() as u128)
                .filter(|p| *p > 0)
                .ok_or("sem preço do BNB agora: digite o valor em BNB")?;
            units
                .checked_mul(WEI_PER_BNB)
                .and_then(|v| v.checked_add(price / 2))
                .ok_or_else(too_big)?
                / price
        }
    };
    if wei == 0 {
        return Err("o valor inicial precisa ser maior que zero".to_owned());
    }
    if wei > MAX_WEI {
        return Err(too_big());
    }
    Ok(wei)
}

/// The run as one wallet sees it: only what was entered since its start.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Book {
    pub stored: Stored,
    /// Where the count begins within the run.
    pub from_ms: i64,
    pub ledger: Arc<Ledger>,
    /// Positions still open that were entered before the start.
    pub excluded_open: usize,
    pub amounts: Amounts,
    /// The BNB price at the start, to type a value in USDT.
    pub start_price: Option<f64>,
    pub real: Option<Arc<RealLog>>,
}

/// Every total, day, curve and list of the live screen comes from here.
pub fn book(
    ledger: &Ledger,
    stored: Stored,
    prices: Option<&Prices>,
    real: Option<Arc<RealLog>>,
) -> Book {
    let since = stored.wallet.since_ms;
    let (ledger, excluded_open) = ledger.since(since);
    let began = ledger
        .run
        .as_ref()
        .map(|r| r.from_ms)
        .or_else(|| ledger.results.first().map(|r| r.at_ms));
    let from_ms = since.max(began.unwrap_or(0));
    let start = Start {
        wei: stored.wallet.initial_wei,
        at_ms: from_ms,
    };
    let amounts = money::convert(&ledger, prices, start, real.as_deref());
    Book {
        start_price: prices.and_then(|p| money::price_at(p, from_ms)),
        stored,
        from_ms,
        ledger: Arc::new(ledger),
        excluded_open,
        amounts,
        real,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::audit::tests::fixture;

    fn wallet(initial_wei: u128, since_ms: i64) -> Wallet {
        Wallet {
            initial_wei,
            since_ms,
        }
    }

    #[test]
    fn the_last_line_is_the_wallet_and_the_one_before_it_is_the_undo() {
        let dir = tempfile::TempDir::new().unwrap();
        let paper = dir.path().join("paper");
        assert_eq!(read(&paper), Stored::default());

        append(&paper, 5, wallet(7, 0)).unwrap();
        let stored = read(&paper);
        assert_eq!(stored.wallet, wallet(7, 0));
        assert_eq!(stored.previous, Some(Wallet::default()));

        append(&paper, 6, wallet(7, 900)).unwrap();
        let stored = read(&paper);
        assert_eq!(stored.wallet, wallet(7, 900));
        assert_eq!(stored.previous, Some(wallet(7, 0)));
        assert_eq!(
            std::fs::read_to_string(paper.join(FILE)).unwrap(),
            "{\"at_ms\":5,\"initial_wei\":\"7\",\"since_ms\":0}\n\
             {\"at_ms\":6,\"initial_wei\":\"7\",\"since_ms\":900}\n"
        );
    }

    #[test]
    fn a_damaged_last_line_falls_back_and_does_not_swallow_the_next() {
        let dir = tempfile::TempDir::new().unwrap();
        let paper = dir.path();
        append(paper, 5, wallet(7, 0)).unwrap();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(paper.join(FILE))
            .unwrap();
        file.write_all(b"{\"at_ms\":6,\"initial_wei\":\"9").unwrap();

        assert_eq!(read(paper).wallet, wallet(7, 0));
        append(paper, 7, wallet(8, 1)).unwrap();
        assert_eq!(read(paper).wallet, wallet(8, 1));
        assert_eq!(read(paper).previous, Some(wallet(7, 0)));
    }

    #[test]
    fn a_link_is_not_written_through_and_an_unreadable_file_is_said() {
        let dir = tempfile::TempDir::new().unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "keep me").unwrap();
        std::os::unix::fs::symlink(&victim, dir.path().join(FILE)).unwrap();

        assert!(append(dir.path(), 5, wallet(7, 0)).is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me");

        let other = dir.path().join("other");
        std::fs::create_dir_all(other.join(FILE)).unwrap();
        assert!(read(&other).error.is_some());
    }

    #[test]
    fn a_typed_value_becomes_wei_exactly_or_is_refused() {
        let bnb = |text| parse_amount(text, Currency::Bnb, None);
        assert_eq!(bnb("0,1"), Ok(DEFAULT_WEI));
        assert_eq!(bnb(" 2.5 "), Ok(2_500_000_000_000_000_000));
        assert_eq!(bnb("0,000000000000000001"), Ok(1));
        for text in [
            "",
            "0",
            "-1",
            "1e3",
            "1.000,5",
            ",5",
            "0,0000000000000000001",
            "1000001",
        ] {
            assert!(bnb(text).is_err(), "{text}");
        }
        // 45 USDT at 450 USDT per BNB is 0.1 BNB.
        let usdt = |text| parse_amount(text, Currency::Usdt, Some(450.0));
        assert_eq!(usdt("45"), Ok(DEFAULT_WEI));
        assert_eq!(usdt("45,00"), Ok(DEFAULT_WEI));
        assert!(usdt("45,0000001").is_err());
        assert!(parse_amount("45", Currency::Usdt, None).is_err());
    }

    #[test]
    fn a_trade_opened_before_a_reset_and_closed_after_it_does_not_count() {
        let all = fixture();
        let trade = all.trades[1].clone();
        // Reset between its buy and its sale.
        let since_ms = trade.buy.at_ms + 1;
        assert!(since_ms < trade.sell.at_ms);
        let stored = Stored {
            wallet: wallet(DEFAULT_WEI, since_ms),
            previous: Some(Wallet::default()),
            error: None,
        };

        let book = book(&all, stored, None, None);

        assert!(!book.ledger.trades.contains(&trade));
        assert!(book.ledger.trades.iter().all(|t| t.buy.at_ms >= since_ms));
        assert!(book.ledger.decisions.iter().all(|d| d.at_ms >= since_ms));
        // Its sale, after the reset, moves nothing; what is left adds up to the trades
        // that count and the failed buys since.
        let trades: i128 = book.ledger.trades.iter().map(|t| t.result_wei).sum();
        assert_eq!(book.amounts.net.wei, trades);
        assert_eq!(
            book.amounts.total.wei - book.amounts.initial.wei,
            trades_as_shown(&book)
        );
        assert!(book.ledger.results.iter().all(|r| r.entry_ms >= since_ms));
    }

    /// The net as the screen writes it, five decimals.
    fn trades_as_shown(book: &Book) -> i128 {
        book.amounts.net.wei / 10_000_000_000_000 * 10_000_000_000_000
    }

    #[test]
    fn a_buy_the_balance_could_not_pay_for_is_marked() {
        let all = fixture();
        let with = |initial_wei| {
            let stored = Stored {
                wallet: wallet(initial_wei, 0),
                ..Stored::default()
            };
            book(&all, stored, None, None).amounts
        };

        assert!(with(DEFAULT_WEI).unaffordable.is_empty());
        // Not one buy of 0.01 BNB fits in 0.005.
        let poor = with(DEFAULT_WEI / 20);
        assert!(!poor.unaffordable.is_empty());
        assert!(poor.trades.iter().all(|t| t.unaffordable));
    }
}
