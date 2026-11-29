//! Normalized rows. Every row says when it happened (`event_time_ms`) and when
//! the bot could have known it (`available_at_ms`); `seq` breaks ties.

use crate::{Amount, Cursor};

const SEP: char = '\u{1f}';

macro_rules! row_cursor {
    ($($t:ty),*) => {$(
        impl $t {
            pub fn cursor(&self) -> Cursor {
                Cursor::new(self.available_at_ms, self.seq)
            }
        }
    )*};
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Table {
    Klines,
    Pairs,
    PairEvents,
    TokenSnapshots,
    Gaps,
}

impl Table {
    pub const ALL: [Table; 5] = [
        Table::Klines,
        Table::Pairs,
        Table::PairEvents,
        Table::TokenSnapshots,
        Table::Gaps,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Table::Klines => "klines",
            Table::Pairs => "pairs",
            Table::PairEvents => "pair_events",
            Table::TokenSnapshots => "token_snapshots",
            Table::Gaps => "gaps",
        }
    }

    pub fn parse(s: &str) -> Option<Table> {
        Table::ALL.into_iter().find(|t| t.as_str() == s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KlineSource {
    Archive,
    Rest,
}

impl KlineSource {
    pub fn as_str(self) -> &'static str {
        match self {
            KlineSource::Archive => "archive",
            KlineSource::Rest => "rest",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "archive" => Some(KlineSource::Archive),
            "rest" => Some(KlineSource::Rest),
            _ => None,
        }
    }
}

/// Prices stay as the exchange's decimal strings. The collector decides `available_at_ms`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kline {
    pub symbol: String,
    pub interval: String,
    pub open_time_ms: i64,
    pub close_time_ms: i64,
    pub open: String,
    pub high: String,
    pub low: String,
    pub close: String,
    pub volume: String,
    pub quote_volume: String,
    pub trades: u64,
    pub source: KlineSource,
    pub event_time_ms: i64,
    pub available_at_ms: i64,
    pub seq: u64,
}

impl Kline {
    pub fn key(&self) -> String {
        format!(
            "{}{SEP}{}{SEP}{}{SEP}{}",
            self.symbol,
            self.interval,
            self.open_time_ms,
            self.source.as_str()
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pair {
    pub pair: String,
    pub token0: String,
    pub token1: String,
    pub factory: String,
    pub block_number: u64,
    pub block_hash: String,
    pub tx_hash: String,
    pub log_index: u64,
    pub event_time_ms: i64,
    pub available_at_ms: i64,
    pub seq: u64,
}

impl Pair {
    pub fn key(&self) -> String {
        self.pair.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairEventKind {
    Sync {
        reserve0: Amount,
        reserve1: Amount,
    },
    Swap {
        sender: String,
        to: String,
        amount0_in: Amount,
        amount1_in: Amount,
        amount0_out: Amount,
        amount1_out: Amount,
    },
    Mint {
        sender: String,
        amount0: Amount,
        amount1: Amount,
    },
    Burn {
        sender: String,
        to: String,
        amount0: Amount,
        amount1: Amount,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairEvent {
    pub pair: String,
    pub kind: PairEventKind,
    pub block_number: u64,
    pub block_hash: String,
    pub tx_hash: String,
    pub tx_index: u64,
    pub log_index: u64,
    pub event_time_ms: i64,
    pub available_at_ms: i64,
    pub seq: u64,
}

impl PairEvent {
    pub fn key(&self) -> String {
        format!("{}{SEP}{}", self.block_hash, self.log_index)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sellable {
    Yes,
    No,
    Unknown,
}

impl Sellable {
    pub fn as_str(self) -> &'static str {
        match self {
            Sellable::Yes => "yes",
            Sellable::No => "no",
            Sellable::Unknown => "unknown",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "yes" => Some(Sellable::Yes),
            "no" => Some(Sellable::No),
            "unknown" => Some(Sellable::Unknown),
            _ => None,
        }
    }
}

/// `total_supply` is a decimal string because ERC-20 supplies are 256-bit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSnapshot {
    pub token: String,
    pub pair: String,
    pub block_number: u64,
    pub bytecode_hash: String,
    pub name: String,
    pub symbol: String,
    pub decimals: Option<u8>,
    pub total_supply: Option<String>,
    pub owner: Option<String>,
    pub creator: Option<String>,
    pub reserve_token: Amount,
    pub reserve_quote: Amount,
    pub lp_burned_share_bps: Option<u32>,
    pub sellable: Sellable,
    pub buy_tax_bps: Option<u32>,
    pub sell_tax_bps: Option<u32>,
    pub method: String,
    pub event_time_ms: i64,
    pub available_at_ms: i64,
    pub seq: u64,
}

impl TokenSnapshot {
    pub fn key(&self) -> String {
        format!(
            "{}{SEP}{}{SEP}{}",
            self.token, self.block_number, self.method
        )
    }
}

/// A missing range of data; absence is recorded, never silent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gap {
    pub source: String,
    pub table: Table,
    pub from_ms: i64,
    pub to_ms: i64,
    pub from_block: Option<u64>,
    pub to_block: Option<u64>,
    pub reason: String,
    pub event_time_ms: i64,
    pub available_at_ms: i64,
    pub seq: u64,
}

impl Gap {
    pub fn key(&self) -> String {
        format!(
            "{}{SEP}{}{SEP}{}{SEP}{}{SEP}{}",
            self.source,
            self.table.as_str(),
            self.from_ms,
            self.to_ms,
            self.reason
        )
    }
}

row_cursor!(Kline, Pair, PairEvent, TokenSnapshot, Gap);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_names_round_trip() {
        for t in Table::ALL {
            assert_eq!(Table::parse(t.as_str()), Some(t));
        }
        assert_eq!(Table::parse("nope"), None);
    }

    #[test]
    fn gap_cursor_uses_available_at_and_seq() {
        let g = Gap {
            source: "s".into(),
            table: Table::Klines,
            from_ms: 1,
            to_ms: 2,
            from_block: None,
            to_block: None,
            reason: "r".into(),
            event_time_ms: 1,
            available_at_ms: 9,
            seq: 4,
        };
        assert_eq!(g.cursor(), Cursor::new(9, 4));
    }
}
