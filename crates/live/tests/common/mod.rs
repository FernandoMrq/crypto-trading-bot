#![allow(dead_code, clippy::unwrap_used)]
//! An in-memory BSC for the executor tests: it mines nothing by itself, answers the reads the
//! executor makes, records every raw transaction it is sent, and can fail sends in the ways a real
//! node does. Nothing here opens a socket.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use bot_core::{Amount, Cursor, OrderIntent, RiskDecision, Side};
use exec::{Clock, KillSwitch};
use k256::elliptic_curve::sec1::ToSec1Point;
use live::pancake::{
    self, SEL_ALLOWANCE, SEL_APPROVE, SEL_BALANCE_OF, SEL_GET_PAIR, SEL_GET_RESERVES, SEL_TOKEN0,
};
use live::tx::{LegacyTx, keccak};
use live::{Address, Anchors, Executor, Journal, LiveConfig, Password, Rpc, ScryptCost, Wallet};
use serde_json::{Value, json};

pub const NOW: i64 = 1_800_000_000_000;
pub const SPEND: u128 = 10_000_000_000_000_000;
/// A token amount large enough that selling it into the fake pool pays out more than zero wei.
pub const SELL: u128 = 5_000_000_000_000_000;

#[derive(Clone, Debug)]
pub enum SendMode {
    Ok,
    /// The node refuses the transaction; it never enters the pool.
    Reject(String),
    /// The node accepts it but the answer is lost (a timeout after the fact).
    AcceptThenError(String),
    /// The request never reaches the node.
    LoseRequest(String),
}

pub struct ChainState {
    pub chain_id: u64,
    pub code: HashMap<String, Vec<u8>>,
    pub balance: u128,
    pub token_balance: u128,
    pub allowance: u128,
    pub gas_price: u128,
    pub reserve_bnb: u128,
    pub reserve_token: u128,
    pub token0_is_token: bool,
    pub token: Address,
    pub pair: Address,
    pub wallet: Address,
    pub mined_count: u64,
    /// The wallet's transaction count at the finalized block.
    pub final_count: u64,
    pub head: u64,
    pub finalized: u64,
    pub pool: BTreeMap<String, (u64, Vec<u8>)>,
    pub receipts: BTreeMap<String, Value>,
    pub sim_error: Option<String>,
    pub send_mode: SendMode,
    pub sends: Vec<Vec<u8>>,
    pub down: bool,
}

#[derive(Clone)]
pub struct Fake(pub Arc<Mutex<ChainState>>);

pub fn hex_hash(raw: &[u8]) -> String {
    format!("0x{}", hex::encode(keccak(raw)))
}

fn word(v: u128) -> Value {
    json!(format!("0x{}", hex::encode(pancake::word_u(v))))
}

fn addr_word(a: &Address) -> Value {
    json!(format!("0x{}", hex::encode(pancake::word_a(a))))
}

impl Fake {
    pub fn new(wallet: Address) -> Self {
        let token = Address::from_bytes([0xaa; 20]);
        let pair = Address::from_bytes([0xcc; 20]);
        let mut code = HashMap::new();
        code.insert(pancake::router().to_lower_hex(), b"router".to_vec());
        code.insert(pancake::factory().to_lower_hex(), b"factory".to_vec());
        Self(Arc::new(Mutex::new(ChainState {
            chain_id: 56,
            code,
            balance: 50_000_000_000_000_000, // 0.05 BNB
            token_balance: 0,
            allowance: 0,
            gas_price: 1_000_000_000,
            reserve_bnb: 100_000_000_000_000_000_000,
            reserve_token: 1_000_000_000_000_000_000_000_000,
            token0_is_token: true,
            token,
            pair,
            wallet,
            mined_count: 0,
            final_count: 0,
            head: 100,
            finalized: 100,
            pool: BTreeMap::new(),
            receipts: BTreeMap::new(),
            sim_error: None,
            send_mode: SendMode::Ok,
            sends: Vec::new(),
            down: false,
        })))
    }

    pub fn anchors() -> Anchors {
        Anchors::new(
            hex::encode(keccak(b"router")),
            hex::encode(keccak(b"factory")),
        )
    }

    pub fn with<T>(&self, f: impl FnOnce(&mut ChainState) -> T) -> T {
        f(&mut self.0.lock().unwrap())
    }

    pub fn sends(&self) -> Vec<Vec<u8>> {
        self.with(|s| s.sends.clone())
    }

    /// Mines `hash` (it must be in the pool) and lets the chain finalize past it: count moves
    /// past its nonce and a final receipt appears.
    pub fn mine(&self, hash: &str, success: bool, logs: Vec<Value>) {
        self.mine_unfinal(hash, success, logs);
        self.finalize();
    }

    /// Mines `hash` in a new head block that is not finalized.
    pub fn mine_unfinal(&self, hash: &str, success: bool, logs: Vec<Value>) {
        self.with(|s| {
            let (nonce, _) = s.pool.remove(hash).expect("transaction is in the pool");
            s.mined_count = s.mined_count.max(nonce + 1);
            s.pool.retain(|_, (n, _)| *n != nonce);
            s.head += 1;
            s.receipts.insert(
                hash.to_owned(),
                json!({"status": if success {"0x1"} else {"0x0"},
                    "blockNumber": format!("{:#x}", s.head),
                    "gasUsed": "0x30d40", "effectiveGasPrice": "0x3b9aca00", "logs": logs}),
            );
        });
    }

    /// Twenty blocks pass and everything mined so far is finalized.
    pub fn finalize(&self) {
        self.with(|s| {
            s.head += 20;
            s.finalized = s.head;
            s.final_count = s.mined_count;
        });
    }

    /// Another transaction (not ours, not journaled) takes `nonce`, and it is finalized.
    pub fn mine_foreign(&self, nonce: u64) {
        self.with(|s| {
            s.mined_count = s.mined_count.max(nonce + 1);
            s.pool.retain(|_, (n, _)| *n != nonce);
        });
        self.finalize();
    }

    pub fn forget(&self, hash: &str) {
        self.with(|s| {
            s.pool.remove(hash);
        });
    }

    fn handle(&self, method: &str, p: &Value) -> Result<Value, String> {
        let mut s = self.0.lock().unwrap();
        if s.down {
            return Err("transport: connection refused".into());
        }
        match method {
            "eth_chainId" => Ok(json!(format!("{:#x}", s.chain_id))),
            "eth_getCode" => {
                let a = p[0].as_str().unwrap().to_ascii_lowercase();
                let c = s.code.get(&a).cloned().unwrap_or_default();
                Ok(json!(format!("0x{}", hex::encode(c))))
            }
            "eth_getBalance" => Ok(json!(format!("{:#x}", s.balance))),
            "eth_gasPrice" => Ok(json!(format!("{:#x}", s.gas_price))),
            "eth_getTransactionCount" => {
                let pending = s.pool.values().map(|(n, _)| n + 1).max().unwrap_or(0);
                let n = match p[1].as_str() {
                    Some("pending") => s.mined_count.max(pending),
                    Some("finalized") => s.final_count,
                    _ => s.mined_count,
                };
                Ok(json!(format!("{n:#x}")))
            }
            "eth_getBlockByNumber" => {
                let n = if p[0] == "finalized" {
                    s.finalized
                } else {
                    s.head
                };
                Ok(json!({"number": format!("{n:#x}")}))
            }
            "eth_call" => Self::eth_call(&s, &p[0]),
            "eth_sendRawTransaction" => {
                let raw = hex::decode(p[0].as_str().unwrap().trim_start_matches("0x")).unwrap();
                let hash = hex_hash(&raw);
                let tx = decode(&raw);
                s.sends.push(raw.clone());
                match s.send_mode.clone() {
                    SendMode::Reject(e) | SendMode::LoseRequest(e) => {
                        if matches!(s.send_mode, SendMode::LoseRequest(_)) {
                            s.sends.pop();
                        }
                        return Err(e);
                    }
                    _ => {}
                }
                if tx.nonce < s.mined_count {
                    return Err("nonce too low".into());
                }
                if s.pool.contains_key(&hash) {
                    return Err("already known".into());
                }
                s.pool.retain(|_, (n, _)| *n != tx.nonce);
                s.pool.insert(hash.clone(), (tx.nonce, raw));
                match s.send_mode.clone() {
                    SendMode::AcceptThenError(e) => Err(e),
                    _ => Ok(json!(hash)),
                }
            }
            "eth_getTransactionReceipt" => Ok(s
                .receipts
                .get(p[0].as_str().unwrap())
                .cloned()
                .unwrap_or(Value::Null)),
            "eth_getTransactionByHash" => {
                let h = p[0].as_str().unwrap();
                Ok(if s.pool.contains_key(h) {
                    json!({"hash": h})
                } else {
                    Value::Null
                })
            }
            other => Err(format!("unsupported method {other}")),
        }
    }

    fn eth_call(s: &ChainState, tx: &Value) -> Result<Value, String> {
        let to = tx["to"].as_str().unwrap().to_ascii_lowercase();
        let data =
            hex::decode(tx["data"].as_str().unwrap_or("0x").trim_start_matches("0x")).unwrap();
        let sel: [u8; 4] = data.get(..4).map_or([0; 4], |d| d.try_into().unwrap());
        let simulating = tx.get("gas").is_some();
        if simulating {
            if let Some(e) = &s.sim_error {
                return Err(e.clone());
            }
            return Ok(if sel == SEL_APPROVE {
                word(1)
            } else {
                json!("0x")
            });
        }
        if to == pancake::factory().to_lower_hex() && sel == SEL_GET_PAIR {
            Ok(addr_word(&s.pair))
        } else if to == s.pair.to_lower_hex() && sel == SEL_GET_RESERVES {
            let (r0, r1) = if s.token0_is_token {
                (s.reserve_token, s.reserve_bnb)
            } else {
                (s.reserve_bnb, s.reserve_token)
            };
            Ok(json!(format!(
                "0x{}{}{}",
                hex::encode(pancake::word_u(r0)),
                hex::encode(pancake::word_u(r1)),
                hex::encode(pancake::word_u(1))
            )))
        } else if to == s.pair.to_lower_hex() && sel == SEL_TOKEN0 {
            Ok(addr_word(&if s.token0_is_token {
                s.token
            } else {
                pancake::wbnb()
            }))
        } else if to == s.token.to_lower_hex() && sel == SEL_BALANCE_OF {
            Ok(word(s.token_balance))
        } else if to == s.token.to_lower_hex() && sel == SEL_ALLOWANCE {
            Ok(word(s.allowance))
        } else {
            Err(format!("unexpected call to {to} {}", hex::encode(sel)))
        }
    }
}

impl Rpc for Fake {
    fn call(
        &self,
        method: &str,
        params: Value,
    ) -> impl std::future::Future<Output = Result<Value, String>> + Send {
        let r = self.handle(method, &params);
        async move { r }
    }
}

// ---- raw transaction decoding (independent of the encoder under test) ----

fn item(b: &[u8]) -> (Vec<u8>, bool, usize) {
    let (len_of_len, base, is_list) = match b[0] {
        0..=0x7f => return (vec![b[0]], false, 1),
        0x80..=0xb7 => (0, 0x80, false),
        0xb8..=0xbf => (usize::from(b[0] - 0xb7), 0, false),
        0xc0..=0xf7 => (0, 0xc0, true),
        _ => (usize::from(b[0] - 0xf7), 0, true),
    };
    let (len, head) = if len_of_len == 0 {
        (usize::from(b[0] - base), 1)
    } else {
        let n = b[1..=len_of_len]
            .iter()
            .fold(0usize, |a, x| (a << 8) | usize::from(*x));
        (n, 1 + len_of_len)
    };
    (b[head..head + len].to_vec(), is_list, head + len)
}

fn list(b: &[u8]) -> Vec<Vec<u8>> {
    let (payload, is_list, _) = item(b);
    assert!(is_list);
    let mut out = Vec::new();
    let mut rest = payload.as_slice();
    while !rest.is_empty() {
        let (p, _, used) = item(rest);
        out.push(p);
        rest = &rest[used..];
    }
    out
}

fn uint(b: &[u8]) -> u128 {
    b.iter().fold(0u128, |a, x| (a << 8) | u128::from(*x))
}

pub struct Decoded {
    pub nonce: u64,
    pub gas_price: u128,
    pub gas_limit: u64,
    pub to: Address,
    pub value: u128,
    pub data: Vec<u8>,
    pub chain_id: u64,
    pub sender: Address,
}

/// Decodes a raw legacy transaction and recovers its signer from the signature.
pub fn decode(raw: &[u8]) -> Decoded {
    let f = list(raw);
    let v = uint(&f[6]) as u64;
    let chain_id = (v - 35) / 2;
    let tx = LegacyTx {
        nonce: uint(&f[0]) as u64,
        gas_price: uint(&f[1]),
        gas_limit: uint(&f[2]) as u64,
        to: Address::from_bytes(f[3].clone().try_into().unwrap()),
        value: uint(&f[4]),
        data: f[5].clone(),
        chain_id,
    };
    let mut rs = [0u8; 64];
    rs[32 - f[7].len()..32].copy_from_slice(&f[7]);
    rs[64 - f[8].len()..].copy_from_slice(&f[8]);
    let sig = k256::ecdsa::Signature::from_slice(&rs).unwrap();
    let rec = k256::ecdsa::RecoveryId::from_byte(((v - 35) % 2) as u8).unwrap();
    let key =
        k256::ecdsa::VerifyingKey::recover_from_prehash(&tx.signing_digest(), &sig, rec).unwrap();
    let point = key.as_affine().to_sec1_point(false);
    let hash = keccak(&point.as_bytes()[1..]);
    let sender = Address::from_bytes(hash[12..].try_into().unwrap());
    Decoded {
        nonce: tx.nonce,
        gas_price: tx.gas_price,
        gas_limit: tx.gas_limit,
        to: tx.to,
        value: tx.value,
        data: tx.data,
        chain_id,
        sender,
    }
}

// ---- executor harness ----

#[derive(Clone)]
pub struct TestClock(pub Arc<AtomicI64>);

impl TestClock {
    pub fn advance(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
    fn sleep_ms(&self, _ms: u64) {}
}

pub const CONFIG: &str = r#"
enabled = true
chain_id = 56
wallet_address = "WALLET"
submission = "public"
submit_url = "https://submit.invalid"
read_urls = ["https://read.invalid"]
journal_dir = "JOURNAL"
kill_switch_dir = "KILL"
max_spend_per_trade_wei = 10000000000000000
max_wallet_balance_wei = 100000000000000000
gas_reserve_wei = 5000000000000000
max_gas_price_wei = 5000000000
max_gas_limit = 500000
swap_gas_limit = 350000
approve_gas_limit = 70000
max_slippage_bps = 500
daily_loss_wei = 50000000000000000
verdict_sha256 = "1111111111111111111111111111111111111111111111111111111111111111"
checklist_sha256 = "2222222222222222222222222222222222222222222222222222222222222222"
"#;

pub struct Bed {
    pub root: tempfile::TempDir,
    pub chain: Fake,
    pub clock: TestClock,
    pub wallet_address: Address,
}

pub type TestExecutor = Executor<Fake, Fake, TestClock>;

impl Bed {
    pub fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let ks = root.path().join("keystore");
        let pw = Password::from_bytes(b"correct horse battery".to_vec());
        let wallet_address = live::create_with_cost(&ks, &pw, ScryptCost::with_log_n(10)).unwrap();
        Self {
            chain: Fake::new(wallet_address),
            clock: TestClock(Arc::new(AtomicI64::new(NOW))),
            root,
            wallet_address,
        }
    }

    pub fn journal_dir(&self) -> PathBuf {
        self.root.path().join("journal")
    }

    pub fn kill_dir(&self) -> PathBuf {
        self.root.path().join("kill")
    }

    pub fn kill(&self) -> KillSwitch {
        KillSwitch::new(&self.kill_dir())
    }

    pub fn wallet(&self) -> Wallet {
        let ks = self.root.path().join("keystore");
        fs::set_permissions(self.root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        live::unlock(
            &ks,
            &Password::from_bytes(b"correct horse battery".to_vec()),
        )
        .unwrap()
    }

    pub fn config(&self) -> LiveConfig {
        self.config_with(|_| {})
    }

    /// The test config with `edit` applied, then approved by the bed's wallet.
    pub fn config_with(&self, edit: impl FnOnce(&mut LiveConfig)) -> LiveConfig {
        let text = CONFIG
            .replace("WALLET", &self.wallet_address.to_lower_hex())
            .replace("JOURNAL", self.journal_dir().to_str().unwrap())
            .replace("KILL", self.kill_dir().to_str().unwrap());
        let mut cfg = LiveConfig::from_toml(&text).unwrap();
        edit(&mut cfg);
        cfg.gate_signature = live::approve(&cfg, &self.wallet()).unwrap();
        cfg
    }

    pub async fn executor(&self) -> TestExecutor {
        self.executor_with(self.config(), self.chain.clone(), None)
            .await
    }

    pub async fn executor_with(
        &self,
        cfg: LiveConfig,
        submitter: Fake,
        crash_after: Option<usize>,
    ) -> TestExecutor {
        let mut journal = Journal::open(&self.journal_dir()).unwrap();
        if let Some(n) = crash_after {
            journal.crash_after(n);
        }
        Executor::start_with(
            cfg,
            self.wallet(),
            self.chain.clone(),
            submitter,
            self.clock.clone(),
            self.kill(),
            journal,
            Fake::anchors(),
        )
        .await
        .unwrap()
    }

    pub fn token(&self) -> Address {
        self.chain.with(|s| s.token)
    }

    pub fn intent(&self, side: Side, amount: u128, seq: u64) -> OrderIntent {
        let (token, pair) = self.chain.with(|s| (s.token, s.pair));
        OrderIntent {
            side,
            pair: pair.to_lower_hex(),
            token: token.to_lower_hex(),
            reason: "test".into(),
            strategy: "s".into(),
            strategy_version: "1".into(),
            config_hash: "h".into(),
            input_cursor: Cursor::new(NOW - 1_000, seq),
            expiry_ms: NOW + 60_000,
            max_spend: Amount(amount),
            min_receive: Amount(0),
            risk_budget: Amount(amount),
        }
    }
}

/// An approved risk decision for `intent`.
pub fn approved(intent: &OrderIntent) -> RiskDecision {
    RiskDecision {
        approved: true,
        rule_version: "t".into(),
        reason: None,
        checks: Vec::new(),
        intent: intent.clone(),
    }
}

/// A `Transfer(from, to, amount)` log of `token`.
pub fn transfer_log(token: &Address, from: &Address, to: &Address, amount: u128) -> Value {
    json!({
        "address": token.to_lower_hex(),
        "topics": [
            format!("0x{}", hex::encode(keccak(b"Transfer(address,address,uint256)"))),
            format!("0x{}", hex::encode(pancake::word_a(from))),
            format!("0x{}", hex::encode(pancake::word_a(to))),
        ],
        "data": format!("0x{}", hex::encode(pancake::word_u(amount))),
    })
}

/// WBNB `Withdrawal(router, amount)`: the BNB a sell pays out.
pub fn withdrawal_log(amount: u128) -> Value {
    json!({
        "address": pancake::wbnb().to_lower_hex(),
        "topics": [
            format!("0x{}", hex::encode(keccak(b"Withdrawal(address,uint256)"))),
            format!("0x{}", hex::encode(pancake::word_a(&pancake::router()))),
        ],
        "data": format!("0x{}", hex::encode(pancake::word_u(amount))),
    })
}
