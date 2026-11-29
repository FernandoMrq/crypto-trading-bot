#![allow(clippy::unwrap_used)]
//! Opt-in fork test: a real buy, approve and sell of CAKE through the real PancakeSwap V2 router
//! on a LOCAL anvil fork of BSC. Ignored by default.
//!
//! ```text
//! anvil --fork-url <a BSC RPC> --chain-id 56 --port 8545      # not installed by this repository
//! FORK_RPC_URL=http://127.0.0.1:8545 cargo test -p bot-live --test fork -- --ignored
//! ```
//!
//! The URL must name this machine; anything else panics before a request is made, so this test can
//! never broadcast to a public node. The wallet is a throwaway key in a temp directory.

mod common;

use std::sync::Arc;
use std::sync::atomic::AtomicI64;
use std::time::{SystemTime, UNIX_EPOCH};

use bot_core::Side;
use common::{Bed, TestClock, approved};
use live::{Address, Executor, Journal, Order, Outcome, Rpc, Step, pancake, positions};
use serde_json::{Value, json};

#[derive(Clone)]
struct LocalNode {
    client: reqwest::Client,
    url: String,
}

impl LocalNode {
    fn from_env() -> Self {
        let url = std::env::var("FORK_RPC_URL").expect("set FORK_RPC_URL to a local anvil fork");
        let host = url
            .split("://")
            .nth(1)
            .unwrap_or("")
            .split([':', '/'])
            .next()
            .unwrap_or("");
        assert!(
            matches!(host, "127.0.0.1" | "localhost"),
            "FORK_RPC_URL must be a local fork, got host {host:?}"
        );
        Self {
            client: reqwest::Client::new(),
            url,
        }
    }
}

impl Rpc for LocalNode {
    fn call(
        &self,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<Value, String>> + Send {
        let body =
            json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
        let (client, url) = (self.client.clone(), self.url.clone());
        async move {
            let bytes = client
                .post(url)
                .header("content-type", "application/json")
                .body(body)
                .send()
                .await
                .map_err(|e| e.without_url().to_string())?
                .bytes()
                .await
                .map_err(|e| e.without_url().to_string())?;
            let v: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            match v.get("error") {
                Some(err) => Err(err["message"].as_str().unwrap_or("rpc error").to_owned()),
                None => Ok(v["result"].clone()),
            }
        }
    }
}

const CAKE: &str = "0x0E09FaBB73Bd3Ade0a17ECC321fD13a19e81cE82";

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs a local anvil fork; see the module doc"]
async fn buy_approve_and_sell_cake_on_a_local_fork() {
    let node = LocalNode::from_env();
    let bed = Bed::new();
    let me = bed.wallet_address;
    node.call(
        "anvil_setBalance",
        json!([me.to_lower_hex(), "0xb1a2bc2ec500000"]),
    )
    .await
    .unwrap(); // 0.8 BNB
    // the throwaway wallet may hold more than the first-stage cap on a fork
    let cfg = bed.config_with(|c| c.max_wallet_balance_wei = 1_000_000_000_000_000_000);
    let now = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    let clock = TestClock(Arc::new(AtomicI64::new(now)));
    let mut ex = Executor::start(
        cfg,
        bed.wallet(),
        node.clone(),
        node.clone(),
        clock,
        bed.kill(),
        Journal::open(&bed.journal_dir()).unwrap(),
    )
    .await
    .unwrap();

    let token = Address::from_hex(CAKE).unwrap();
    let pair = live::chain::view(
        &node,
        &pancake::factory(),
        &pancake::view_call(pancake::SEL_GET_PAIR, &[&token, &pancake::wbnb()]),
    )
    .await
    .unwrap();
    let pair = Address::from_bytes(pair[12..32].try_into().unwrap());
    let mut intent = bed.intent(Side::Buy, 10_000_000_000_000_000, 1);
    intent.token = token.to_lower_hex();
    intent.pair = pair.to_lower_hex();
    intent.expiry_ms = now + 60_000;
    // anvil mines each transaction at once; receipts count only once final, so push the
    // finalized block past it (zero seconds apart, so the next swap's deadline still holds)
    let finalize = || node.call("anvil_mine", json!(["0x100", "0x0"]));

    let d = approved(&intent);
    ex.submit(&Order {
        intent: &intent,
        decision: &d,
        step: Step::Swap,
        snapshot: None,
        tax_bps: 0,
    })
    .await
    .unwrap();
    finalize().await.unwrap();
    assert_eq!(ex.reconcile().await.unwrap()[0].outcome, Outcome::Confirmed);
    let held = positions(ex.journal())[&token.to_lower_hex()];
    assert!(held > 0, "the buy delivered no CAKE");

    let mut sell = intent.clone();
    sell.side = Side::Sell;
    sell.max_spend = bot_core::Amount(held);
    sell.input_cursor.seq = 2;
    let d = approved(&sell);
    for step in [Step::Approve, Step::Swap] {
        ex.submit(&Order {
            intent: &sell,
            decision: &d,
            step,
            snapshot: None,
            tax_bps: 0,
        })
        .await
        .unwrap();
        finalize().await.unwrap();
        assert_eq!(ex.reconcile().await.unwrap()[0].outcome, Outcome::Confirmed);
    }
    assert_eq!(positions(ex.journal())[&token.to_lower_hex()], 0);
}
