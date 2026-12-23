//! Why real money is off: each requirement of the live gate, judged from files. Anything
//! missing, unreadable, malformed or unknown does not count. Nothing here writes, and there
//! is nothing that could turn live trading on.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::audit::Ledger;
use crate::health;

const DAYS_NEEDED: i64 = 14;
const TRADES_NEEDED: usize = 100;
const DAY_MS: i64 = 86_400_000;
/// Configuration, verdict, checklist and model cards are a few kilobytes.
const FILE_CAP: u64 = 1 << 20;
/// One line per pause or resume.
const HISTORY_CAP: u64 = 4 << 20;
/// The models of today are under 100 KB.
const MODEL_CAP: u64 = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Met {
    Yes,
    No,
    /// Counts as `No`; the difference is told to the operator.
    Unreadable,
    /// Read, but with something this window cannot verify. Counts as `No`.
    Unverified,
}

impl Met {
    pub fn word(self) -> &'static str {
        match self {
            Met::Yes => "ok",
            Met::No => "falta",
            Met::Unreadable => "não deu para ler",
            Met::Unverified => "não deu para conferir",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Requirement {
    pub name: &'static str,
    pub met: Met,
    /// The line shown, in plain words.
    pub title: String,
    /// How it was judged, files and all; shown on hover.
    pub value: String,
    /// What is worth reading without hovering.
    pub note: Option<String>,
}

/// Where the gate's files are.
#[derive(Debug, Clone)]
pub struct Files {
    /// The repository, for `config/` and `.docs/`.
    pub repo: PathBuf,
    pub data: PathBuf,
    /// The wallet file. Only its existence is checked; it is never opened.
    pub keystore: PathBuf,
}

/// One paper run: its log, and the newest data its status saw.
pub struct Run {
    pub ledger: Arc<Ledger>,
    pub last_row_ms: Option<i64>,
    /// The log could not be read, so the counts cannot be trusted.
    pub unreadable: bool,
}

type Judged = (Met, String);

fn met(value: impl Into<String>) -> Judged {
    (Met::Yes, value.into())
}

fn missing(value: impl Into<String>) -> Judged {
    (Met::No, value.into())
}

fn unreadable(value: impl Into<String>) -> Judged {
    (Met::Unreadable, value.into())
}

/// `current` is the run on screen: its model and configuration are the ones that count.
pub fn requirements(
    files: &Files,
    runs: &[Run],
    current: Option<&Ledger>,
    now_ms: i64,
) -> Vec<Requirement> {
    let evidence = current.and_then(|current| paper_evidence(runs, current, now_ms));
    let broken = runs.iter().any(|r| r.unreadable);
    let count = |have: fn(&Evidence) -> i64, need: i64, unit: &str| {
        if broken {
            return unreadable("o registro de uma execução não pôde ser lido");
        }
        let Some(e) = &evidence else {
            return unreadable("a execução atual ainda não registrou nenhuma ordem");
        };
        let value = format!(
            "{} de {need} {unit}; limites de risco e sim.toml não entram na conta",
            have(e)
        );
        if have(e) >= need {
            met(value)
        } else {
            missing(value)
        }
    };
    let config = live_config(&files.repo);
    let model = current
        .and_then(|c| c.run.as_ref())
        .map(|r| r.model.as_str());
    let still = |have: fn(&Evidence) -> i64, need: i64, unit: &str| {
        let evidence = evidence.as_ref().filter(|_| !broken)?;
        let left = need - have(evidence);
        let verb = if left == 1 { "Falta" } else { "Faltam" };
        (left > 0).then(|| format!("{verb} {left} dos {need} {unit} de teste"))
    };
    // Name, judgement, the count still missing, and whether the text is worth showing.
    [
        (
            "Dias de teste deste modelo",
            count(|e| e.days, DAYS_NEEDED, "dias"),
            still(|e| e.days, DAYS_NEEDED, "dias"),
            false,
        ),
        (
            "Trades de teste deste modelo",
            count(|e| e.trades as i64, TRADES_NEEDED as i64, "trades"),
            still(|e| e.trades as i64, TRADES_NEEDED as i64, "trades"),
            false,
        ),
        (
            "Aprovação final do modelo",
            verdict(files, model, &config),
            None,
            false,
        ),
        ("Carteira do robô", wallet(files, &config), None, false),
        ("Limites de valor", caps(&config), None, true),
        (
            "Lista de conferência assinada",
            checklist(&files.repo, &config),
            None,
            false,
        ),
        (
            "Pausa de compras testada",
            kill_switch(&files.data),
            None,
            true,
        ),
        (
            "Comando para operar com dinheiro real",
            missing("o comando para operar com dinheiro real ainda não existe"),
            None,
            false,
        ),
    ]
    .into_iter()
    .map(|(name, (met, value), still, shown)| Requirement {
        name,
        met,
        title: still.unwrap_or_else(|| format!("{name}: {}", met.word())),
        note: (shown && met == Met::Yes).then(|| value.clone()),
        value,
    })
    .collect()
}

struct Evidence {
    days: i64,
    trades: usize,
}

/// Paper days and trades of the current model and configuration over every run.
///
/// A run counts from when the bot started it: what it replayed before that is the past, not
/// paper operation. Days are the union of those periods, and overlapping holdings of one pair
/// are one trade, however many logs or lines name it.
fn paper_evidence(runs: &[Run], current: &Ledger, now_ms: i64) -> Option<Evidence> {
    let identity = |l: &Ledger| {
        let r = l.run.as_ref()?;
        Some((
            r.strategy.clone(),
            r.strategy_version.clone(),
            r.model.clone(),
            r.risk_rule_version.clone(),
            l.config_hash.clone()?,
        ))
    };
    let wanted = identity(current)?;
    let (mut spans, mut trades) = (Vec::new(), Vec::new());
    for run in runs {
        if identity(&run.ledger).as_ref() != Some(&wanted) {
            continue;
        }
        let Some(start) = run.ledger.run.as_ref() else {
            continue;
        };
        // Started with the clock behind: when it really ran is unknown.
        if start.started_ms < start.from_ms {
            continue;
        }
        let from = start.started_ms;
        // A time in the future is not a time the bot ran to.
        let past = |ms: Option<i64>| ms.filter(|ms| *ms <= now_ms);
        if let Some(to) = past(run.ledger.last_ms).max(past(run.last_row_ms))
            && to > from
        {
            spans.push((from, to));
        }
        trades.extend(
            run.ledger
                .trades
                .iter()
                .filter(|t| (start.started_ms..=now_ms).contains(&t.buy.at_ms))
                .map(|t| (t.pair.as_str(), t.buy.at_ms, t.sell.at_ms)),
        );
    }

    spans.sort_unstable();
    let (mut covered, mut until) = (0i64, i64::MIN);
    for (from, to) in spans {
        covered = covered.saturating_add(to.saturating_sub(from.max(until)).max(0));
        until = until.max(to);
    }

    // Two live runs with another `sim.toml` fill the same position at different instants.
    trades.sort_unstable();
    let (mut count, mut held) = (0, None);
    for (pair, buy, sell) in trades {
        if held.is_none_or(|(p, until)| p != pair || buy > until) {
            count += 1;
            held = Some((pair, sell.max(buy)));
        }
    }
    Some(Evidence {
        days: covered / DAY_MS,
        trades: count,
    })
}

/// The file's bytes; `None` when it does not exist.
fn read(path: &Path, cap: u64) -> std::io::Result<Option<Vec<u8>>> {
    match exec::read_regular(path, cap) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `{"decision": "go", "model_hash": <sha256 of the model file>}` in `config/verdict.json`,
/// the file whose own sha256 `config/live.toml` names.
fn verdict(files: &Files, model: Option<&str>, config: &Result<LiveConfig, Judged>) -> Judged {
    let bytes = match read(&files.repo.join("config/verdict.json"), FILE_CAP) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return missing("config/verdict.json não existe"),
        Err(_) => return unreadable("config/verdict.json"),
    };
    let Ok(verdict) = serde_json::from_slice::<Value>(&bytes) else {
        return unreadable("config/verdict.json não é um JSON válido");
    };
    match verdict["decision"].as_str() {
        Some("go") => {}
        Some("no-go") => return missing("o veredito é \"no-go\""),
        _ => return unreadable("veredito desconhecido em config/verdict.json"),
    }
    let Some(hash) = verdict["model_hash"].as_str() else {
        return unreadable("config/verdict.json não diz o hash do modelo");
    };
    let Some(model) = model else {
        return unreadable("não deu para saber o modelo atual");
    };
    match model_file_hash(&files.data, model) {
        Some(actual) if actual.eq_ignore_ascii_case(hash) => {}
        Some(_) => return missing("o veredito é de outro modelo"),
        None => return unreadable("não achei o arquivo do modelo atual"),
    }
    match config {
        Ok(c) if c.verdict_sha256.eq_ignore_ascii_case(&sha256(&bytes)) => {
            met(format!("\"go\" para {model}"))
        }
        Ok(_) => missing("config/live.toml não aprova a versão atual do veredito"),
        Err(why) => why.clone(),
    }
}

/// The sha256 of the `model.onnx` beside the card that names `model`.
fn model_file_hash(data: &Path, model: &str) -> Option<String> {
    let folder = std::fs::read_dir(data.join("models"))
        .ok()?
        .filter_map(Result::ok)
        .map(|dir| dir.path())
        .find(|dir| {
            read(&dir.join("model.json"), FILE_CAP)
                .ok()
                .flatten()
                .and_then(|card| serde_json::from_slice::<Value>(&card).ok())
                .is_some_and(|card| card["model_id"].as_str() == Some(model))
        })?;
    let bytes = read(&folder.join("model.onnx"), MODEL_CAP).ok()??;
    Some(sha256(&bytes))
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Submission {
    Public,
    Private,
}

fn default_max_tax_bps() -> u32 {
    500
}
fn default_max_ttl_ms() -> i64 {
    60_000
}
fn default_confirm_blocks() -> u64 {
    15
}

/// `config/live.toml` as the real command reads it. `LiveConfig` of
/// `crates/live/src/preflight.rs`, which this window must not depend on: the same fields,
/// defaults and refusal of unknown keys. Change both together.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
// Some fields are only required to be there with the right type.
#[allow(dead_code)]
struct LiveConfig {
    enabled: bool,
    #[serde(default)]
    gate_signature: String,
    chain_id: u64,
    #[serde(default)]
    wallet_address: String,
    submission: Submission,
    submit_url: String,
    read_urls: Vec<String>,
    journal_dir: String,
    kill_switch_dir: String,
    max_spend_per_trade_wei: u64,
    max_wallet_balance_wei: u64,
    gas_reserve_wei: u64,
    max_gas_price_wei: u64,
    max_gas_limit: u64,
    swap_gas_limit: u64,
    approve_gas_limit: u64,
    max_slippage_bps: u32,
    #[serde(default = "default_max_tax_bps")]
    max_tax_bps: u32,
    daily_loss_wei: u64,
    #[serde(default = "default_max_ttl_ms")]
    max_ttl_ms: i64,
    #[serde(default = "default_confirm_blocks")]
    confirm_blocks: u64,
    #[serde(default)]
    verdict_sha256: String,
    #[serde(default)]
    checklist_sha256: String,
}

impl LiveConfig {
    /// `LiveConfig::validate` of `preflight.rs`, but for the wallet address and the two
    /// hashes, which each have their own line.
    fn refusal(&self) -> Option<&'static str> {
        const BPS: u32 = 10_000;
        const MIN_TTL_MS: i64 = 5_000;
        // `chain::host` of `crates/live`.
        let host = |url: &str| {
            let rest = url.split_once("://").map_or(url, |(_, r)| r);
            let auth = rest.split(['/', '?', '#']).next().unwrap_or_default();
            let host = auth.rsplit('@').next().unwrap_or_default();
            host.split(':')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase()
        };
        let https = |url: &str| url.starts_with("https://") && !host(url).is_empty();
        if self.chain_id != 56 {
            Some("chain_id deve ser 56")
        } else if self.max_spend_per_trade_wei == 0
            || self.max_wallet_balance_wei == 0
            || self.max_gas_price_wei == 0
            || self.max_gas_limit == 0
            || self.max_slippage_bps == 0
            || self.max_slippage_bps >= BPS
            || self.swap_gas_limit == 0
            || self.approve_gas_limit == 0
            || self.swap_gas_limit > self.max_gas_limit
            || self.approve_gas_limit > self.max_gas_limit
            || self.max_tax_bps >= BPS
            || self.daily_loss_wei == 0
            || self.max_ttl_ms < MIN_TTL_MS
            || self.confirm_blocks == 0
        {
            Some("há um limite zerado, ausente ou incoerente")
        } else if self.journal_dir.is_empty() || self.kill_switch_dir.is_empty() {
            Some("journal_dir e kill_switch_dir precisam estar preenchidos")
        } else if !https(&self.submit_url)
            || self.read_urls.is_empty()
            || !self.read_urls.iter().all(|u| https(u))
        {
            Some("submit_url e read_urls precisam ser endereços https")
        } else if self.submission == Submission::Private
            && self
                .read_urls
                .iter()
                .any(|u| host(u) == host(&self.submit_url))
        {
            Some("o envio privado usa um servidor que também é de leitura")
        } else {
            None
        }
    }
}

fn live_config(repo: &Path) -> Result<LiveConfig, Judged> {
    let bytes = match read(&repo.join("config/live.toml"), FILE_CAP) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Err(missing("config/live.toml não existe")),
        Err(_) => return Err(unreadable("config/live.toml")),
    };
    let text = String::from_utf8(bytes).map_err(|_| unreadable("config/live.toml"))?;
    text.parse::<toml::Table>()
        .map_err(|_| unreadable("config/live.toml não é um TOML válido"))?;
    // The parser's own message would quote the file.
    toml::from_str(&text).map_err(|_| {
        missing("config/live.toml tem um campo desconhecido, faltando ou de tipo errado")
    })
}

fn wallet(files: &Files, config: &Result<LiveConfig, Judged>) -> Judged {
    let config = match config {
        Ok(config) => config,
        Err(why) => return why.clone(),
    };
    let address = &config.wallet_address;
    let digits = address.strip_prefix("0x").unwrap_or(address);
    if digits.len() != 40 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return missing("sem endereço de carteira em config/live.toml");
    }
    if digits.bytes().all(|b| b == b'0') {
        return missing("o endereço da carteira em config/live.toml é o endereço zero");
    }
    match std::fs::metadata(&files.keystore) {
        Ok(m) if m.is_file() && m.len() > 0 => {
            met("endereço configurado e arquivo da carteira criado (o conteúdo não é aberto)")
        }
        Ok(m) if m.is_file() => missing("o arquivo da carteira está vazio"),
        Ok(_) => missing("o arquivo da carteira não foi criado"),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            missing("o arquivo da carteira não foi criado")
        }
        Err(_) => unreadable("arquivo da carteira"),
    }
}

fn caps(config: &Result<LiveConfig, Judged>) -> Judged {
    let config = match config {
        Ok(config) => config,
        Err(why) => return why.clone(),
    };
    if let Some(why) = config.refusal() {
        return missing(format!("config/live.toml seria recusado: {why}"));
    }
    let bnb = |wei: u64| health::bnb(wei.into()).trim_start_matches('+').to_owned();
    met(format!(
        "por compra {} · perda por dia {} · saldo {}",
        bnb(config.max_spend_per_trade_wei),
        bnb(config.daily_loss_wei),
        bnb(config.max_wallet_balance_wei),
    ))
}

/// The checklist whose hash the configuration names, under the operator's signature. The
/// signature itself takes the wallet code to verify, which this window does not have, so
/// this line is never `ok`.
fn checklist(repo: &Path, config: &Result<LiveConfig, Judged>) -> Judged {
    let text = match read(&repo.join(".docs/ops/live-enablement.md"), FILE_CAP) {
        Ok(Some(text)) => text,
        Ok(None) => return missing("a checklist ainda não foi escrita"),
        Err(_) => return unreadable(".docs/ops/live-enablement.md"),
    };
    let config = match config {
        Ok(config) => config,
        Err(why) => return why.clone(),
    };
    // 65 bytes, `r || s || v`, as `preflight` takes them.
    let signature = config.gate_signature.trim_start_matches("0x");
    let signed = signature.len() == 130
        && signature.bytes().all(|b| b.is_ascii_hexdigit())
        && matches!(
            signature
                .get(128..)
                .and_then(|v| u8::from_str_radix(v, 16).ok()),
            Some(0 | 1 | 27 | 28)
        );
    if !config.checklist_sha256.eq_ignore_ascii_case(&sha256(&text)) {
        missing("config/live.toml não aprova a versão atual da checklist")
    } else if !signed {
        missing("sem a assinatura do operador em config/live.toml")
    } else {
        (
            Met::Unverified,
            "a versão confere; só o comando real consegue conferir a assinatura".into(),
        )
    }
}

/// A pause followed by a resume, as `cryptobot stop` and this window record them.
fn kill_switch(data: &Path) -> Judged {
    let text = match read(&data.join("paper/control.jsonl"), HISTORY_CAP) {
        Ok(Some(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        Ok(None) => return missing("nunca foi pausado e retomado"),
        Err(_) => return unreadable("control.jsonl"),
    };
    let (mut paused, mut last) = (false, None);
    for record in text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|r| r["mode"] == "paper" && r["kind"] == "kill_switch")
    {
        match record["state"].as_str() {
            Some("set") => paused = true,
            Some("cleared") if paused => {
                paused = false;
                last = record["at_ms"].as_i64().or(last);
            }
            _ => {}
        }
    }
    match last {
        Some(at) => met(format!(
            "pausado e retomado pela última vez em {}",
            health::when(at)
        )),
        None => missing("nunca foi pausado e retomado"),
    }
}

#[cfg(test)]
pub mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::audit::{Leg, RunStart, Trade};

    const DAY0: i64 = 1_795_996_800_000;
    /// After every run the tests make.
    const NOW: i64 = DAY0 + 30 * DAY_MS;

    fn run(started: i64, from: i64, to: i64, trades: &[i64]) -> Run {
        let mut ledger = Ledger::default();
        ledger.run = Some(RunStart {
            strategy: "model_signal".into(),
            strategy_version: "1".into(),
            model: "gbt-test".into(),
            risk_rule_version: "risk-1".into(),
            from_ms: from,
            started_ms: started,
        });
        ledger.config_hash = Some("c1".into());
        ledger.last_ms = Some(to);
        ledger.trades = trades
            .iter()
            .map(|at| Trade {
                pair: "0xp".into(),
                token: "0xt".into(),
                buy: Leg {
                    at_ms: *at,
                    ..Leg::default()
                },
                sell: Leg::default(),
                result_wei: 1,
                exit: "exit:take_profit".into(),
                outcome: "filled".into(),
                position: Default::default(),
            })
            .collect();
        Run {
            ledger: Arc::new(ledger),
            last_row_ms: None,
            unreadable: false,
        }
    }

    fn evidence(runs: &[Run]) -> (i64, usize) {
        let e = paper_evidence(runs, &runs[0].ledger, NOW).unwrap();
        (e.days, e.trades)
    }

    /// A `config/live.toml` that `preflight` accepts, but for the signature.
    const LIVE_TOML: &str = r#"enabled = false
gate_signature = "0xSIGNATURE"
chain_id = 56
wallet_address = "0x1111111111111111111111111111111111111111"
submission = "public"
submit_url = "https://submit.example"
read_urls = ["https://read.example"]
journal_dir = "/tmp/journal"
kill_switch_dir = "/tmp/kill"
max_spend_per_trade_wei = 10000000000000000
max_wallet_balance_wei = 100000000000000000
gas_reserve_wei = 5000000000000000
max_gas_price_wei = 5000000000
max_gas_limit = 500000
swap_gas_limit = 350000
approve_gas_limit = 70000
max_slippage_bps = 500
daily_loss_wei = 50000000000000000
verdict_sha256 = "VERDICT"
checklist_sha256 = "CHECKLIST"
"#;

    #[test]
    fn what_the_real_command_would_refuse_is_never_ok() {
        const WALLET: usize = 3;
        const CAPS: usize = 4;
        const CHECKLIST: usize = 5;
        const VERDICT: usize = 2;
        let dir = tempfile::TempDir::new().unwrap();
        let (files, runs) = everything_met(dir.path());
        let live = files.repo.join("config/live.toml");
        let good = std::fs::read_to_string(&live).unwrap();
        let edited = |from: &str, to: &str, lines: &[usize]| {
            assert!(good.contains(from), "{from}");
            std::fs::write(&live, good.replacen(from, to, 1)).unwrap();
            let states = states(&files, &runs);
            for &line in lines {
                assert_ne!(states[line], Met::Yes, "{to:?} left line {line} ok");
            }
        };
        let address = "0x1111111111111111111111111111111111111111";
        let zero = "0x0000000000000000000000000000000000000000";

        edited(address, zero, &[WALLET]);
        edited("chain_id = 56", "chain_id = 97", &[CAPS]);
        edited("max_gas_limit = 500000", "max_gas_limit = 0", &[CAPS]);
        edited(
            "swap_gas_limit = 350000",
            "swap_gas_limit = 500001",
            &[CAPS],
        );
        edited(
            "approve_gas_limit = 70000",
            "approve_gas_limit = 0",
            &[CAPS],
        );
        edited("slippage_bps = 500", "slippage_bps = 10000", &[CAPS]);
        edited("gas_price_wei = 5000000000", "gas_price_wei = 0", &[CAPS]);
        for extra in [
            "max_tax_bps = 10000",
            "max_ttl_ms = 4999",
            "confirm_blocks = 0",
        ] {
            edited("chain_id = 56", &format!("chain_id = 56\n{extra}"), &[CAPS]);
        }
        edited("\"/tmp/journal\"", "\"\"", &[CAPS]);
        edited("https://submit.example", "http://submit.example", &[CAPS]);
        edited("[\"https://read.example\"]", "[]", &[CAPS]);
        edited(
            "submission = \"public\"\nsubmit_url = \"https://submit.example\"",
            "submission = \"private\"\nsubmit_url = \"https://READ.example/p\"",
            &[CAPS],
        );
        edited(
            "chain_id = 56",
            "chain_id = 56\nmax_spend_wei = 1",
            &[WALLET, CAPS, CHECKLIST],
        );
        edited("enabled = false\n", "", &[WALLET, CAPS, CHECKLIST]);
        edited("verdict_sha256 = \"", "verdict_sha256 = \"0", &[VERDICT]);

        std::fs::write(&live, &good).unwrap();
        assert_ne!(states(&files, &runs)[CHECKLIST], Met::Yes, "not verified");
        std::fs::write(&files.keystore, "").unwrap();
        assert_ne!(states(&files, &runs)[WALLET], Met::Yes, "empty keystore");
        std::fs::write(files.data.join("models/m/model.onnx"), "another\n").unwrap();
        assert_ne!(
            states(&files, &runs)[VERDICT],
            Met::Yes,
            "another model file"
        );
    }

    #[test]
    fn only_time_the_bot_was_running_counts() {
        const MINUTE: i64 = 60_000;
        // Two one-minute runs 20 days apart; the second replays the whole gap.
        let later = DAY0 + 20 * DAY_MS;
        let gap_trade = [DAY0 + DAY_MS];
        let first = run(DAY0, DAY0, DAY0 + MINUTE, &[]);
        let second = run(later, DAY0, later + MINUTE, &gap_trade);
        assert_eq!(evidence(&[first, second]), (0, 0));

        // A row dated in the future adds no time.
        let mut future = run(DAY0, DAY0, DAY0 + MINUTE, &[]);
        future.last_row_ms = Some(DAY0 + 400 * DAY_MS);
        assert_eq!(evidence(&[future]), (0, 0));
    }

    #[test]
    fn a_duplicated_audit_line_counts_once() {
        let twice = [DAY0 + 1, DAY0 + 1, DAY0 + 2];
        assert_eq!(evidence(&[run(DAY0, DAY0, DAY0 + DAY_MS, &twice)]), (1, 2));
    }

    #[test]
    fn one_position_seen_by_two_live_runs_counts_once() {
        let sold_after = |mut run: Run, ms: i64| {
            for t in &mut Arc::make_mut(&mut run.ledger).trades {
                t.sell.at_ms = t.buy.at_ms + ms;
            }
            run
        };
        // The same two positions, filled 450 ms apart because the runs differ in latency.
        let to = DAY0 + DAY_MS;
        let fast = sold_after(run(DAY0, DAY0, to, &[DAY0 + 1_000, DAY0 + 20_000]), 9_000);
        let slow = sold_after(run(DAY0, DAY0, to, &[DAY0 + 1_450, DAY0 + 20_450]), 9_000);
        assert_eq!(evidence(&[fast, slow]), (1, 2));
    }

    #[test]
    fn a_run_started_with_the_clock_behind_does_not_count() {
        let behind = run(0, DAY0, DAY0 + 20 * DAY_MS, &[DAY0 + 1]);
        assert_eq!(evidence(&[behind]), (0, 0));
    }

    /// Every file requirement met: 14 days, 100 trades, verdict, wallet, caps, checklist
    /// and an exercised kill switch.
    pub fn everything_met(dir: &Path) -> (Files, Vec<Run>) {
        let files = Files {
            repo: dir.join("repo"),
            data: dir.join("data"),
            keystore: dir.join("wallet.keystore.json"),
        };
        for folder in [
            "repo/config",
            "repo/.docs/ops",
            "data/paper",
            "data/models/m",
        ] {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
        }
        let write = |path: &str, text: &str| std::fs::write(dir.join(path), text).unwrap();
        let hash = |text: &str| sha256(text.as_bytes());
        write("wallet.keystore.json", "{}");
        write("repo/.docs/ops/live-enablement.md", "signed\n");
        let verdict = format!(r#"{{"decision":"go","model_hash":"{}"}}"#, hash("model\n"));
        write("repo/config/verdict.json", &verdict);
        write("data/models/m/model.onnx", "model\n");
        write(
            "data/models/m/model.json",
            &format!(
                r#"{{"model_id":"gbt-test","onnx_sha256":"{}"}}"#,
                hash("model\n")
            ),
        );
        write(
            "repo/config/live.toml",
            &LIVE_TOML
                .replace("SIGNATURE", &format!("{}1b", "a".repeat(128)))
                .replace("VERDICT", &hash(&verdict))
                .replace("CHECKLIST", &hash("signed\n")),
        );
        write(
            "data/paper/control.jsonl",
            "{\"mode\":\"paper\",\"kind\":\"kill_switch\",\"state\":\"set\",\"at_ms\":1}\n\
             {\"mode\":\"paper\",\"kind\":\"kill_switch\",\"state\":\"cleared\",\"at_ms\":2}\n",
        );
        let trades: Vec<i64> = (0..100).map(|i| DAY0 + i * 3_600_000).collect();
        let runs = vec![run(DAY0, DAY0, DAY0 + 14 * DAY_MS, &trades)];
        (files, runs)
    }

    fn states(files: &Files, runs: &[Run]) -> Vec<Met> {
        requirements(files, runs, Some(&runs[0].ledger), NOW)
            .iter()
            .map(|r| r.met)
            .collect()
    }

    #[test]
    fn with_every_file_in_place_only_the_missing_command_remains() {
        let dir = tempfile::TempDir::new().unwrap();
        let (files, runs) = everything_met(dir.path());

        let all = requirements(&files, &runs, Some(&runs[0].ledger), NOW);
        let (last, rest) = all.split_last().unwrap();

        // The checklist's signature cannot be verified here; everything else is.
        for (line, r) in rest.iter().enumerate() {
            let expected = if line == 5 { Met::Unverified } else { Met::Yes };
            assert_eq!(r.met, expected, "{r:?}");
        }
        assert_eq!(
            (last.met, last.value.as_str()),
            (
                Met::No,
                "o comando para operar com dinheiro real ainda não existe"
            )
        );
        let note = "limites de risco e sim.toml não entram na conta";
        assert_eq!(rest[0].value, format!("14 de 14 dias; {note}"));
        assert_eq!(rest[1].value, format!("100 de 100 trades; {note}"));
    }

    #[test]
    fn missing_unreadable_and_unknown_files_do_not_count() {
        use Met::{No, Unreadable, Yes};
        let dir = tempfile::TempDir::new().unwrap();
        let (files, runs) = everything_met(dir.path());
        let empty = Files {
            repo: dir.path().join("none"),
            data: dir.path().join("none"),
            keystore: dir.path().join("none"),
        };
        let nothing = requirements(&empty, &[], None, NOW);
        assert_eq!(
            nothing.iter().map(|r| r.met).collect::<Vec<_>>(),
            [Unreadable, Unreadable, No, No, No, No, No, No]
        );

        let write = |path: &str, text: &str| std::fs::write(dir.path().join(path), text).unwrap();
        write("repo/config/live.toml", "wallet_address = \n");
        write("repo/config/verdict.json", r#"{"decision":"maybe"}"#);
        write("data/paper/control.jsonl", "not json\n");
        assert_eq!(
            states(&files, &runs),
            [
                Yes, Yes, Unreadable, Unreadable, Unreadable, Unreadable, No, No
            ]
        );
        write(
            "repo/config/verdict.json",
            r#"{"decision":"go","model_hash":"other"}"#,
        );
        assert_eq!(states(&files, &runs)[2], No);
    }

    #[test]
    fn a_replayed_day_counts_once() {
        let trades = [DAY0 + 1, DAY0 + 2, DAY0 + DAY_MS + 1];
        let first = run(DAY0, DAY0, DAY0 + 2 * DAY_MS, &trades);
        // A restart two days later replays the same period and goes on one more day. It
        // saw one trade less, as after a pause.
        let later = [trades[0], DAY0 + 2 * DAY_MS + 1];
        let replay = run(DAY0 + 2 * DAY_MS, DAY0, DAY0 + 3 * DAY_MS, &later);
        assert_eq!(evidence(&[first, replay]), (3, 4));

        // Data from before the first start was never operated on.
        let past = run(DAY0 + DAY_MS, DAY0, DAY0 + 3 * DAY_MS, &trades);
        assert_eq!(evidence(&[past]), (2, 1));
    }

    #[test]
    fn another_model_or_configuration_does_not_count() {
        let current = run(DAY0, DAY0, DAY0 + DAY_MS, &[DAY0 + 1]);
        let mut other = run(DAY0, DAY0, DAY0 + 9 * DAY_MS, &[DAY0 + 2, DAY0 + 3]);
        Arc::make_mut(&mut other.ledger).config_hash = Some("c2".into());

        assert_eq!(evidence(&[current, other]), (1, 1));
    }
}
