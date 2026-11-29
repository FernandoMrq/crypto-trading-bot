//! The chain as this crate sees it: one JSON-RPC port and typed helpers over it. The adapter that
//! speaks HTTP lives in the composition root; tests use an in-memory chain.

use std::future::Future;

use serde_json::{Value, json};

use crate::keystore::Address;

/// One JSON-RPC request. `Err` carries a secret-free message: either the transport failed (the
/// request may or may not have reached the node) or the node answered with an error.
pub trait Rpc {
    fn call(
        &self,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<Value, String>> + Send;
}

pub type ChainResult<T> = Result<T, String>;

pub fn hex_addr(a: &Address) -> String {
    a.to_lower_hex()
}

/// Lowercased host of `url` (no scheme, credentials, port, path or query).
pub fn host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let auth = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = auth.rsplit('@').next().unwrap_or_default();
    host.split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// `text` with every URL cut to its scheme and host: a path or query may carry an API key, and
/// error text reaches the journal and the terminal.
pub fn redact_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let scheme_start = rest[..i]
            .rfind(|c: char| !c.is_ascii_alphanumeric())
            .map_or(0, |p| p + 1);
        out.push_str(&rest[..scheme_start]);
        let tail = &rest[i + 3..];
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | '"' | '\'' | ',' | ';' | '>'))
            .unwrap_or(tail.len());
        out.push_str(&rest[scheme_start..i + 3]);
        out.push_str(&host(&tail[..end]));
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// Number of the `tag` block (`"latest"` or `"finalized"`).
pub async fn block_number(rpc: &impl Rpc, tag: &str) -> ChainResult<u64> {
    let b = rpc
        .call("eth_getBlockByNumber", json!([tag, false]))
        .await?;
    let n = quantity(&b["number"])?;
    u64::try_from(n).map_err(|_| "block number out of range".into())
}

pub fn quantity(v: &Value) -> ChainResult<u128> {
    v.as_str()
        .and_then(|s| s.strip_prefix("0x"))
        .and_then(|s| u128::from_str_radix(s, 16).ok())
        .ok_or_else(|| format!("expected a hex quantity, got {v}"))
}

pub fn bytes(v: &Value) -> ChainResult<Vec<u8>> {
    v.as_str()
        .and_then(|s| s.strip_prefix("0x"))
        .and_then(|s| hex::decode(s).ok())
        .ok_or_else(|| format!("expected hex bytes, got {v}"))
}

pub async fn chain_id(rpc: &impl Rpc) -> ChainResult<u64> {
    let v = quantity(&rpc.call("eth_chainId", json!([])).await?)?;
    u64::try_from(v).map_err(|_| "chain id out of range".into())
}

pub async fn code(rpc: &impl Rpc, a: &Address) -> ChainResult<Vec<u8>> {
    bytes(
        &rpc.call("eth_getCode", json!([hex_addr(a), "latest"]))
            .await?,
    )
}

pub async fn balance(rpc: &impl Rpc, a: &Address) -> ChainResult<u128> {
    quantity(
        &rpc.call("eth_getBalance", json!([hex_addr(a), "latest"]))
            .await?,
    )
}

pub async fn gas_price(rpc: &impl Rpc) -> ChainResult<u128> {
    quantity(&rpc.call("eth_gasPrice", json!([])).await?)
}

/// `block` is `"latest"`, `"pending"` or `"finalized"`.
pub async fn tx_count(rpc: &impl Rpc, a: &Address, block: &str) -> ChainResult<u64> {
    let v = quantity(
        &rpc.call("eth_getTransactionCount", json!([hex_addr(a), block]))
            .await?,
    )?;
    u64::try_from(v).map_err(|_| "nonce out of range".into())
}

/// Exactly the fields a signed transaction will carry, so the simulation is of that transaction.
pub struct CallSpec<'a> {
    pub from: &'a Address,
    pub to: &'a Address,
    pub value: u128,
    pub data: &'a [u8],
    pub gas: u64,
    pub gas_price: u128,
}

pub async fn eth_call(rpc: &impl Rpc, c: &CallSpec<'_>) -> ChainResult<Vec<u8>> {
    let tx = json!({
        "from": hex_addr(c.from), "to": hex_addr(c.to),
        "value": format!("{:#x}", c.value), "data": format!("0x{}", hex::encode(c.data)),
        "gas": format!("{:#x}", c.gas), "gasPrice": format!("{:#x}", c.gas_price),
    });
    bytes(&rpc.call("eth_call", json!([tx, "latest"])).await?)
}

/// A read-only call without value or gas settings.
pub async fn view(rpc: &impl Rpc, to: &Address, data: &[u8]) -> ChainResult<Vec<u8>> {
    let tx = json!({"to": hex_addr(to), "data": format!("0x{}", hex::encode(data))});
    bytes(&rpc.call("eth_call", json!([tx, "latest"])).await?)
}

/// The broadcast. Only `Executor::broadcast` calls it (a test greps the workspace for that).
pub(crate) async fn send_raw(rpc: &impl Rpc, raw: &[u8]) -> ChainResult<String> {
    let v = rpc
        .call(
            "eth_sendRawTransaction",
            json!([format!("0x{}", hex::encode(raw))]),
        )
        .await?;
    v.as_str()
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| "node returned no transaction hash".into())
}

#[derive(Debug, Clone)]
pub struct Log {
    pub address: [u8; 20],
    pub topics: Vec<[u8; 32]>,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Receipt {
    pub success: bool,
    pub block: u64,
    pub gas_used: u64,
    pub effective_gas_price: Option<u128>,
    pub logs: Vec<Log>,
}

fn fixed<const N: usize>(v: &Value) -> ChainResult<[u8; N]> {
    bytes(v)?
        .try_into()
        .map_err(|_| format!("expected {N} bytes"))
}

fn parse_receipt(v: &Value) -> ChainResult<Receipt> {
    let q = |k: &str| quantity(&v[k]);
    let logs = v["logs"]
        .as_array()
        .ok_or("receipt without logs")?
        .iter()
        .map(|l| {
            Ok(Log {
                address: fixed(&l["address"])?,
                topics: l["topics"]
                    .as_array()
                    .ok_or("log without topics")?
                    .iter()
                    .map(fixed)
                    .collect::<ChainResult<_>>()?,
                data: bytes(&l["data"])?,
            })
        })
        .collect::<ChainResult<_>>()?;
    Ok(Receipt {
        success: q("status")? == 1,
        block: u64::try_from(q("blockNumber")?).map_err(|_| "block out of range")?,
        gas_used: u64::try_from(q("gasUsed")?).map_err(|_| "gas out of range")?,
        effective_gas_price: v.get("effectiveGasPrice").and_then(|p| quantity(p).ok()),
        logs,
    })
}

/// `None` while the transaction is not in a block.
pub async fn receipt(rpc: &impl Rpc, hash: &str) -> ChainResult<Option<Receipt>> {
    let v = rpc.call("eth_getTransactionReceipt", json!([hash])).await?;
    if v.is_null() {
        return Ok(None);
    }
    parse_receipt(&v).map(Some)
}

/// `true` when the node knows the transaction (pending or mined).
pub async fn knows_tx(rpc: &impl Rpc, hash: &str) -> ChainResult<bool> {
    Ok(!rpc
        .call("eth_getTransactionByHash", json!([hash]))
        .await?
        .is_null())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_lose_their_path_query_and_credentials() {
        let e = "error sending request for url (https://user:pw@rpc.example.com:8545/v1/SECRETKEY?k=SECRET2): timeout; also wss://ws.example/SECRET3";
        let r = redact_urls(e);
        assert!(!r.contains("SECRET") && !r.contains("pw@"), "{r}");
        assert_eq!(
            r,
            "error sending request for url (https://rpc.example.com): timeout; also wss://ws.example"
        );
        assert_eq!(redact_urls("no url here"), "no url here");
        assert_eq!(host("https://BSC.Example.org/x"), "bsc.example.org");
    }
}
