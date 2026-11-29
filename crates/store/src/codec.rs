//! Arrow conversions for each core row type. They live here, not in `bot-core`,
//! because the core crate must stay free of IO and storage dependencies.
//!
//! `Amount` is a 16-byte big-endian column: Arrow decimals are signed and cannot
//! hold the top half of the `u128` range.

use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, FixedSizeBinaryArray, FixedSizeBinaryBuilder, Int64Array, StringArray,
    UInt8Array, UInt32Array, UInt64Array,
};
use arrow::record_batch::RecordBatch;
use bot_core::{
    Amount, Cursor, Gap, Kline, KlineSource, Pair, PairEvent, PairEventKind, Sellable, Table,
    TokenSnapshot,
};

use crate::{Result, StoreError, StoreRow};

#[derive(Default)]
struct Cols(Vec<(&'static str, ArrayRef, bool)>);

impl Cols {
    fn req(mut self, name: &'static str, array: ArrayRef) -> Self {
        self.0.push((name, array, false));
        self
    }

    fn opt(mut self, name: &'static str, array: ArrayRef) -> Self {
        self.0.push((name, array, true));
        self
    }

    fn build(self) -> Result<RecordBatch> {
        Ok(RecordBatch::try_from_iter_with_nullable(self.0)?)
    }
}

fn strs<'a>(it: impl Iterator<Item = &'a str>) -> ArrayRef {
    Arc::new(StringArray::from_iter_values(it))
}

fn opt_strs<'a>(it: impl Iterator<Item = Option<&'a str>>) -> ArrayRef {
    Arc::new(StringArray::from_iter(it))
}

fn i64s(it: impl Iterator<Item = i64>) -> ArrayRef {
    Arc::new(Int64Array::from_iter_values(it))
}

fn u64s(it: impl Iterator<Item = u64>) -> ArrayRef {
    Arc::new(UInt64Array::from_iter_values(it))
}

fn opt_u64s(it: impl Iterator<Item = Option<u64>>) -> ArrayRef {
    Arc::new(UInt64Array::from_iter(it))
}

fn opt_u32s(it: impl Iterator<Item = Option<u32>>) -> ArrayRef {
    Arc::new(UInt32Array::from_iter(it))
}

fn opt_u8s(it: impl Iterator<Item = Option<u8>>) -> ArrayRef {
    Arc::new(UInt8Array::from_iter(it))
}

fn amounts(it: impl Iterator<Item = Option<Amount>>) -> Result<ArrayRef> {
    let mut builder = FixedSizeBinaryBuilder::new(16);
    for a in it {
        match a {
            Some(a) => builder.append_value(a.0.to_be_bytes())?,
            None => builder.append_null(),
        }
    }
    Ok(Arc::new(builder.finish()))
}

struct Reader<'a>(&'a RecordBatch);

impl Reader<'_> {
    fn col<T: 'static>(&self, name: &str) -> Result<&T> {
        self.0
            .column_by_name(name)
            .and_then(|c| c.as_any().downcast_ref::<T>())
            .ok_or_else(|| StoreError::Schema(format!("missing or mistyped column {name}")))
    }

    fn strs(&self, name: &str) -> Result<Vec<String>> {
        Ok(self
            .opt_strs(name)?
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect())
    }

    fn opt_strs(&self, name: &str) -> Result<Vec<Option<String>>> {
        let a = self.col::<StringArray>(name)?;
        Ok(a.iter().map(|v| v.map(str::to_owned)).collect())
    }

    fn i64s(&self, name: &str) -> Result<Vec<i64>> {
        Ok(self.col::<Int64Array>(name)?.values().to_vec())
    }

    fn u64s(&self, name: &str) -> Result<Vec<u64>> {
        Ok(self.col::<UInt64Array>(name)?.values().to_vec())
    }

    fn opt_u64s(&self, name: &str) -> Result<Vec<Option<u64>>> {
        Ok(self.col::<UInt64Array>(name)?.iter().collect())
    }

    fn opt_u32s(&self, name: &str) -> Result<Vec<Option<u32>>> {
        Ok(self.col::<UInt32Array>(name)?.iter().collect())
    }

    fn opt_u8s(&self, name: &str) -> Result<Vec<Option<u8>>> {
        Ok(self.col::<UInt8Array>(name)?.iter().collect())
    }

    fn opt_amounts(&self, name: &str) -> Result<Vec<Option<Amount>>> {
        let a = self.col::<FixedSizeBinaryArray>(name)?;
        (0..a.len())
            .map(|i| {
                if a.is_null(i) {
                    return Ok(None);
                }
                let bytes: [u8; 16] = a
                    .value(i)
                    .try_into()
                    .map_err(|_| StoreError::Schema(format!("bad amount width in {name}")))?;
                Ok(Some(Amount(u128::from_be_bytes(bytes))))
            })
            .collect()
    }

    fn amounts(&self, name: &str) -> Result<Vec<Amount>> {
        self.opt_amounts(name)?
            .into_iter()
            .map(|a| a.ok_or_else(|| StoreError::Schema(format!("null in required {name}"))))
            .collect()
    }
}

fn parse<T>(value: &str, what: &str, f: fn(&str) -> Option<T>) -> Result<T> {
    f(value).ok_or_else(|| StoreError::Schema(format!("unknown {what}: {value}")))
}

fn need<T>(value: Option<T>, name: &str) -> Result<T> {
    value.ok_or_else(|| StoreError::Schema(format!("null in {name}")))
}

impl StoreRow for Kline {
    const TABLE: Table = Table::Klines;

    fn to_batch(rows: &[Self]) -> Result<RecordBatch> {
        let s = |f: fn(&Kline) -> &str| strs(rows.iter().map(f));
        Cols::default()
            .req("symbol", s(|r| &r.symbol))
            .req("interval", s(|r| &r.interval))
            .req("open_time_ms", i64s(rows.iter().map(|r| r.open_time_ms)))
            .req("close_time_ms", i64s(rows.iter().map(|r| r.close_time_ms)))
            .req("open", s(|r| &r.open))
            .req("high", s(|r| &r.high))
            .req("low", s(|r| &r.low))
            .req("close", s(|r| &r.close))
            .req("volume", s(|r| &r.volume))
            .req("quote_volume", s(|r| &r.quote_volume))
            .req("trades", u64s(rows.iter().map(|r| r.trades)))
            .req("source", strs(rows.iter().map(|r| r.source.as_str())))
            .req("event_time_ms", i64s(rows.iter().map(|r| r.event_time_ms)))
            .req(
                "available_at_ms",
                i64s(rows.iter().map(|r| r.available_at_ms)),
            )
            .req("seq", u64s(rows.iter().map(|r| r.seq)))
            .build()
    }

    fn from_batch(batch: &RecordBatch) -> Result<Vec<Self>> {
        let r = Reader(batch);
        let (mut symbol, mut interval) = (r.strs("symbol")?, r.strs("interval")?);
        let (open_time_ms, close_time_ms) = (r.i64s("open_time_ms")?, r.i64s("close_time_ms")?);
        let (mut open, mut high, mut low) = (r.strs("open")?, r.strs("high")?, r.strs("low")?);
        let (mut close, mut volume) = (r.strs("close")?, r.strs("volume")?);
        let mut quote_volume = r.strs("quote_volume")?;
        let (trades, source) = (r.u64s("trades")?, r.strs("source")?);
        let (event_time_ms, available_at_ms, seq) = (
            r.i64s("event_time_ms")?,
            r.i64s("available_at_ms")?,
            r.u64s("seq")?,
        );
        (0..batch.num_rows())
            .map(|i| {
                Ok(Kline {
                    symbol: std::mem::take(&mut symbol[i]),
                    interval: std::mem::take(&mut interval[i]),
                    open_time_ms: open_time_ms[i],
                    close_time_ms: close_time_ms[i],
                    open: std::mem::take(&mut open[i]),
                    high: std::mem::take(&mut high[i]),
                    low: std::mem::take(&mut low[i]),
                    close: std::mem::take(&mut close[i]),
                    volume: std::mem::take(&mut volume[i]),
                    quote_volume: std::mem::take(&mut quote_volume[i]),
                    trades: trades[i],
                    source: parse(&source[i], "kline source", KlineSource::parse)?,
                    event_time_ms: event_time_ms[i],
                    available_at_ms: available_at_ms[i],
                    seq: seq[i],
                })
            })
            .collect()
    }

    fn key(&self) -> String {
        Kline::key(self)
    }

    fn cursor(&self) -> Cursor {
        Kline::cursor(self)
    }
}

impl StoreRow for Pair {
    const TABLE: Table = Table::Pairs;

    fn to_batch(rows: &[Self]) -> Result<RecordBatch> {
        let s = |f: fn(&Pair) -> &str| strs(rows.iter().map(f));
        Cols::default()
            .req("pair", s(|r| &r.pair))
            .req("token0", s(|r| &r.token0))
            .req("token1", s(|r| &r.token1))
            .req("factory", s(|r| &r.factory))
            .req("block_number", u64s(rows.iter().map(|r| r.block_number)))
            .req("block_hash", s(|r| &r.block_hash))
            .req("tx_hash", s(|r| &r.tx_hash))
            .req("log_index", u64s(rows.iter().map(|r| r.log_index)))
            .req("event_time_ms", i64s(rows.iter().map(|r| r.event_time_ms)))
            .req(
                "available_at_ms",
                i64s(rows.iter().map(|r| r.available_at_ms)),
            )
            .req("seq", u64s(rows.iter().map(|r| r.seq)))
            .build()
    }

    fn from_batch(batch: &RecordBatch) -> Result<Vec<Self>> {
        let r = Reader(batch);
        let (mut pair, mut token0, mut token1) =
            (r.strs("pair")?, r.strs("token0")?, r.strs("token1")?);
        let (mut factory, mut block_hash, mut tx_hash) = (
            r.strs("factory")?,
            r.strs("block_hash")?,
            r.strs("tx_hash")?,
        );
        let (block_number, log_index) = (r.u64s("block_number")?, r.u64s("log_index")?);
        let (event_time_ms, available_at_ms, seq) = (
            r.i64s("event_time_ms")?,
            r.i64s("available_at_ms")?,
            r.u64s("seq")?,
        );
        Ok((0..batch.num_rows())
            .map(|i| Pair {
                pair: std::mem::take(&mut pair[i]),
                token0: std::mem::take(&mut token0[i]),
                token1: std::mem::take(&mut token1[i]),
                factory: std::mem::take(&mut factory[i]),
                block_number: block_number[i],
                block_hash: std::mem::take(&mut block_hash[i]),
                tx_hash: std::mem::take(&mut tx_hash[i]),
                log_index: log_index[i],
                event_time_ms: event_time_ms[i],
                available_at_ms: available_at_ms[i],
                seq: seq[i],
            })
            .collect())
    }

    fn key(&self) -> String {
        Pair::key(self)
    }

    fn cursor(&self) -> Cursor {
        Pair::cursor(self)
    }
}

type AmountOf = fn(&PairEventKind) -> Option<Amount>;

fn kind_name(kind: &PairEventKind) -> &'static str {
    match kind {
        PairEventKind::Sync { .. } => "sync",
        PairEventKind::Swap { .. } => "swap",
        PairEventKind::Mint { .. } => "mint",
        PairEventKind::Burn { .. } => "burn",
    }
}

fn sender_of(kind: &PairEventKind) -> Option<&str> {
    match kind {
        PairEventKind::Swap { sender, .. }
        | PairEventKind::Mint { sender, .. }
        | PairEventKind::Burn { sender, .. } => Some(sender),
        PairEventKind::Sync { .. } => None,
    }
}

fn to_of(kind: &PairEventKind) -> Option<&str> {
    match kind {
        PairEventKind::Swap { to, .. } | PairEventKind::Burn { to, .. } => Some(to),
        _ => None,
    }
}

impl StoreRow for PairEvent {
    const TABLE: Table = Table::PairEvents;

    fn to_batch(rows: &[Self]) -> Result<RecordBatch> {
        use PairEventKind as K;
        let a = |f: AmountOf| amounts(rows.iter().map(|r| f(&r.kind)));
        Cols::default()
            .req("pair", strs(rows.iter().map(|r| r.pair.as_str())))
            .req("kind", strs(rows.iter().map(|r| kind_name(&r.kind))))
            .opt("sender", opt_strs(rows.iter().map(|r| sender_of(&r.kind))))
            .opt("to", opt_strs(rows.iter().map(|r| to_of(&r.kind))))
            .opt(
                "reserve0",
                a(|k| match k {
                    K::Sync { reserve0, .. } => Some(*reserve0),
                    _ => None,
                })?,
            )
            .opt(
                "reserve1",
                a(|k| match k {
                    K::Sync { reserve1, .. } => Some(*reserve1),
                    _ => None,
                })?,
            )
            .opt(
                "amount0_in",
                a(|k| match k {
                    K::Swap { amount0_in, .. } => Some(*amount0_in),
                    _ => None,
                })?,
            )
            .opt(
                "amount1_in",
                a(|k| match k {
                    K::Swap { amount1_in, .. } => Some(*amount1_in),
                    _ => None,
                })?,
            )
            .opt(
                "amount0_out",
                a(|k| match k {
                    K::Swap { amount0_out, .. } => Some(*amount0_out),
                    _ => None,
                })?,
            )
            .opt(
                "amount1_out",
                a(|k| match k {
                    K::Swap { amount1_out, .. } => Some(*amount1_out),
                    _ => None,
                })?,
            )
            .opt(
                "amount0",
                a(|k| match k {
                    K::Mint { amount0, .. } | K::Burn { amount0, .. } => Some(*amount0),
                    _ => None,
                })?,
            )
            .opt(
                "amount1",
                a(|k| match k {
                    K::Mint { amount1, .. } | K::Burn { amount1, .. } => Some(*amount1),
                    _ => None,
                })?,
            )
            .req("block_number", u64s(rows.iter().map(|r| r.block_number)))
            .req(
                "block_hash",
                strs(rows.iter().map(|r| r.block_hash.as_str())),
            )
            .req("tx_hash", strs(rows.iter().map(|r| r.tx_hash.as_str())))
            .req("tx_index", u64s(rows.iter().map(|r| r.tx_index)))
            .req("log_index", u64s(rows.iter().map(|r| r.log_index)))
            .req("event_time_ms", i64s(rows.iter().map(|r| r.event_time_ms)))
            .req(
                "available_at_ms",
                i64s(rows.iter().map(|r| r.available_at_ms)),
            )
            .req("seq", u64s(rows.iter().map(|r| r.seq)))
            .build()
    }

    fn from_batch(batch: &RecordBatch) -> Result<Vec<Self>> {
        let r = Reader(batch);
        let (mut pair, kind) = (r.strs("pair")?, r.strs("kind")?);
        let (mut sender, mut to) = (r.opt_strs("sender")?, r.opt_strs("to")?);
        let (reserve0, reserve1) = (r.opt_amounts("reserve0")?, r.opt_amounts("reserve1")?);
        let (amount0_in, amount1_in) = (r.opt_amounts("amount0_in")?, r.opt_amounts("amount1_in")?);
        let (amount0_out, amount1_out) =
            (r.opt_amounts("amount0_out")?, r.opt_amounts("amount1_out")?);
        let (amount0, amount1) = (r.opt_amounts("amount0")?, r.opt_amounts("amount1")?);
        let (block_number, tx_index, log_index) = (
            r.u64s("block_number")?,
            r.u64s("tx_index")?,
            r.u64s("log_index")?,
        );
        let (mut block_hash, mut tx_hash) = (r.strs("block_hash")?, r.strs("tx_hash")?);
        let (event_time_ms, available_at_ms, seq) = (
            r.i64s("event_time_ms")?,
            r.i64s("available_at_ms")?,
            r.u64s("seq")?,
        );
        (0..batch.num_rows())
            .map(|i| {
                let kind = match kind[i].as_str() {
                    "sync" => PairEventKind::Sync {
                        reserve0: need(reserve0[i], "reserve0")?,
                        reserve1: need(reserve1[i], "reserve1")?,
                    },
                    "swap" => PairEventKind::Swap {
                        sender: need(sender[i].take(), "sender")?,
                        to: need(to[i].take(), "to")?,
                        amount0_in: need(amount0_in[i], "amount0_in")?,
                        amount1_in: need(amount1_in[i], "amount1_in")?,
                        amount0_out: need(amount0_out[i], "amount0_out")?,
                        amount1_out: need(amount1_out[i], "amount1_out")?,
                    },
                    "mint" => PairEventKind::Mint {
                        sender: need(sender[i].take(), "sender")?,
                        amount0: need(amount0[i], "amount0")?,
                        amount1: need(amount1[i], "amount1")?,
                    },
                    "burn" => PairEventKind::Burn {
                        sender: need(sender[i].take(), "sender")?,
                        to: need(to[i].take(), "to")?,
                        amount0: need(amount0[i], "amount0")?,
                        amount1: need(amount1[i], "amount1")?,
                    },
                    other => {
                        return Err(StoreError::Schema(format!("unknown pair event: {other}")));
                    }
                };
                Ok(PairEvent {
                    pair: std::mem::take(&mut pair[i]),
                    kind,
                    block_number: block_number[i],
                    block_hash: std::mem::take(&mut block_hash[i]),
                    tx_hash: std::mem::take(&mut tx_hash[i]),
                    tx_index: tx_index[i],
                    log_index: log_index[i],
                    event_time_ms: event_time_ms[i],
                    available_at_ms: available_at_ms[i],
                    seq: seq[i],
                })
            })
            .collect()
    }

    fn key(&self) -> String {
        PairEvent::key(self)
    }

    fn cursor(&self) -> Cursor {
        PairEvent::cursor(self)
    }
}

impl StoreRow for TokenSnapshot {
    const TABLE: Table = Table::TokenSnapshots;

    fn to_batch(rows: &[Self]) -> Result<RecordBatch> {
        let s = |f: fn(&TokenSnapshot) -> &str| strs(rows.iter().map(f));
        let o = |f: fn(&TokenSnapshot) -> Option<&str>| opt_strs(rows.iter().map(f));
        Cols::default()
            .req("token", s(|r| &r.token))
            .req("pair", s(|r| &r.pair))
            .req("block_number", u64s(rows.iter().map(|r| r.block_number)))
            .req("bytecode_hash", s(|r| &r.bytecode_hash))
            .req("name", s(|r| &r.name))
            .req("symbol", s(|r| &r.symbol))
            .opt("decimals", opt_u8s(rows.iter().map(|r| r.decimals)))
            .opt("total_supply", o(|r| r.total_supply.as_deref()))
            .opt("owner", o(|r| r.owner.as_deref()))
            .opt("creator", o(|r| r.creator.as_deref()))
            .req(
                "reserve_token",
                amounts(rows.iter().map(|r| Some(r.reserve_token)))?,
            )
            .req(
                "reserve_quote",
                amounts(rows.iter().map(|r| Some(r.reserve_quote)))?,
            )
            .opt(
                "lp_burned_share_bps",
                opt_u32s(rows.iter().map(|r| r.lp_burned_share_bps)),
            )
            .req("sellable", strs(rows.iter().map(|r| r.sellable.as_str())))
            .opt("buy_tax_bps", opt_u32s(rows.iter().map(|r| r.buy_tax_bps)))
            .opt(
                "sell_tax_bps",
                opt_u32s(rows.iter().map(|r| r.sell_tax_bps)),
            )
            .req("method", s(|r| &r.method))
            .req("event_time_ms", i64s(rows.iter().map(|r| r.event_time_ms)))
            .req(
                "available_at_ms",
                i64s(rows.iter().map(|r| r.available_at_ms)),
            )
            .req("seq", u64s(rows.iter().map(|r| r.seq)))
            .build()
    }

    fn from_batch(batch: &RecordBatch) -> Result<Vec<Self>> {
        let r = Reader(batch);
        let (mut token, mut pair) = (r.strs("token")?, r.strs("pair")?);
        let mut bytecode_hash = r.strs("bytecode_hash")?;
        let (mut name, mut symbol, mut method) =
            (r.strs("name")?, r.strs("symbol")?, r.strs("method")?);
        let (mut total_supply, mut owner, mut creator) = (
            r.opt_strs("total_supply")?,
            r.opt_strs("owner")?,
            r.opt_strs("creator")?,
        );
        let (block_number, decimals) = (r.u64s("block_number")?, r.opt_u8s("decimals")?);
        let (reserve_token, reserve_quote) =
            (r.amounts("reserve_token")?, r.amounts("reserve_quote")?);
        let (lp_burned_share_bps, buy_tax_bps, sell_tax_bps) = (
            r.opt_u32s("lp_burned_share_bps")?,
            r.opt_u32s("buy_tax_bps")?,
            r.opt_u32s("sell_tax_bps")?,
        );
        let sellable = r.strs("sellable")?;
        let (event_time_ms, available_at_ms, seq) = (
            r.i64s("event_time_ms")?,
            r.i64s("available_at_ms")?,
            r.u64s("seq")?,
        );
        (0..batch.num_rows())
            .map(|i| {
                Ok(TokenSnapshot {
                    token: std::mem::take(&mut token[i]),
                    pair: std::mem::take(&mut pair[i]),
                    block_number: block_number[i],
                    bytecode_hash: std::mem::take(&mut bytecode_hash[i]),
                    name: std::mem::take(&mut name[i]),
                    symbol: std::mem::take(&mut symbol[i]),
                    decimals: decimals[i],
                    total_supply: total_supply[i].take(),
                    owner: owner[i].take(),
                    creator: creator[i].take(),
                    reserve_token: reserve_token[i],
                    reserve_quote: reserve_quote[i],
                    lp_burned_share_bps: lp_burned_share_bps[i],
                    sellable: parse(&sellable[i], "sellable", Sellable::parse)?,
                    buy_tax_bps: buy_tax_bps[i],
                    sell_tax_bps: sell_tax_bps[i],
                    method: std::mem::take(&mut method[i]),
                    event_time_ms: event_time_ms[i],
                    available_at_ms: available_at_ms[i],
                    seq: seq[i],
                })
            })
            .collect()
    }

    fn key(&self) -> String {
        TokenSnapshot::key(self)
    }

    fn cursor(&self) -> Cursor {
        TokenSnapshot::cursor(self)
    }
}

impl StoreRow for Gap {
    const TABLE: Table = Table::Gaps;

    fn to_batch(rows: &[Self]) -> Result<RecordBatch> {
        Cols::default()
            .req("source", strs(rows.iter().map(|r| r.source.as_str())))
            .req("table", strs(rows.iter().map(|r| r.table.as_str())))
            .req("from_ms", i64s(rows.iter().map(|r| r.from_ms)))
            .req("to_ms", i64s(rows.iter().map(|r| r.to_ms)))
            .opt("from_block", opt_u64s(rows.iter().map(|r| r.from_block)))
            .opt("to_block", opt_u64s(rows.iter().map(|r| r.to_block)))
            .req("reason", strs(rows.iter().map(|r| r.reason.as_str())))
            .req("event_time_ms", i64s(rows.iter().map(|r| r.event_time_ms)))
            .req(
                "available_at_ms",
                i64s(rows.iter().map(|r| r.available_at_ms)),
            )
            .req("seq", u64s(rows.iter().map(|r| r.seq)))
            .build()
    }

    fn from_batch(batch: &RecordBatch) -> Result<Vec<Self>> {
        let r = Reader(batch);
        let (mut source, table, mut reason) =
            (r.strs("source")?, r.strs("table")?, r.strs("reason")?);
        let (from_ms, to_ms) = (r.i64s("from_ms")?, r.i64s("to_ms")?);
        let (from_block, to_block) = (r.opt_u64s("from_block")?, r.opt_u64s("to_block")?);
        let (event_time_ms, available_at_ms, seq) = (
            r.i64s("event_time_ms")?,
            r.i64s("available_at_ms")?,
            r.u64s("seq")?,
        );
        (0..batch.num_rows())
            .map(|i| {
                Ok(Gap {
                    source: std::mem::take(&mut source[i]),
                    table: parse(&table[i], "table", Table::parse)?,
                    from_ms: from_ms[i],
                    to_ms: to_ms[i],
                    from_block: from_block[i],
                    to_block: to_block[i],
                    reason: std::mem::take(&mut reason[i]),
                    event_time_ms: event_time_ms[i],
                    available_at_ms: available_at_ms[i],
                    seq: seq[i],
                })
            })
            .collect()
    }

    fn key(&self) -> String {
        Gap::key(self)
    }

    fn cursor(&self) -> Cursor {
        Gap::cursor(self)
    }
}
