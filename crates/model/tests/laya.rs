//! Bounded Laya advisor: state parity, cache determinism, timeout/failure fallback and
//! veto-only authority over the numeric gate.

#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use bot_core::features::{FeatureConfig, FeatureSet};
use bot_core::{
    Amount, Context, ContextConfig, EntryGate, Event, Pair, PairEvent, PairEventKind, Sellable,
    TokenSnapshot,
};
use model::{
    LayaAdvice, LayaAdvisor, LayaBackend, LayaConfig, LayaHttpBackend, LayaVeto, LayaVetoOutcome,
    ModelSignal, OnnxModel, Scorer, SignalConfig, format_feature, outcome_question, render_state,
    sanitize_text,
};
use sha2::{Digest, Sha256};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
const WBNB: &str = "0xbb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c";
const T0: i64 = 1_000_000;

fn config(revision: &str, timeout_ms: u64) -> LayaConfig {
    LayaConfig {
        checkpoint_revision: revision.into(),
        timeout_ms,
    }
}

struct FixedBackend {
    p: f64,
    calls: AtomicUsize,
}

impl FixedBackend {
    fn new(p: f64) -> Self {
        Self {
            p,
            calls: AtomicUsize::new(0),
        }
    }
}

impl LayaBackend for FixedBackend {
    fn score(&self, _: &str, _: &str) -> Result<f64, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.p)
    }
}

struct ErrorBackend {
    calls: AtomicUsize,
}

impl LayaBackend for ErrorBackend {
    fn score(&self, _: &str, _: &str) -> Result<f64, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err("backend unavailable".into())
    }
}

struct RecordingBackend {
    p: f64,
    states: Mutex<Vec<String>>,
    revisions: Mutex<Vec<String>>,
}

impl LayaBackend for RecordingBackend {
    fn score(&self, state: &str, checkpoint_revision: &str) -> Result<f64, String> {
        self.states.lock().unwrap().push(state.to_owned());
        self.revisions
            .lock()
            .unwrap()
            .push(checkpoint_revision.to_owned());
        Ok(self.p)
    }
}

struct SlowBackend {
    sleep_ms: u64,
}

impl LayaBackend for SlowBackend {
    fn score(&self, _: &str, _: &str) -> Result<f64, String> {
        std::thread::sleep(std::time::Duration::from_millis(self.sleep_ms));
        Ok(0.9)
    }
}

fn advisor(backend: Arc<dyn LayaBackend>) -> Arc<LayaAdvisor> {
    Arc::new(LayaAdvisor::new(backend, config("rev-1", 100)).unwrap())
}

fn test_features() -> FeatureSet {
    FeatureSet::new(FeatureConfig {
        quote_token: WBNB.into(),
        decision_ages_ms: vec![120_000, 300_000, 900_000, 3_600_000],
        windows_ms: vec![60_000, 300_000, 900_000],
        market_symbols: vec!["BNBUSDT".into(), "BTCUSDT".into()],
        kline_interval: "1m".into(),
        kline_windows: vec![5, 15, 60],
        snapshot_methods: vec!["simulate_v1".into(), "eth_call".into()],
    })
    .unwrap()
}

fn manifest_sha(features: &FeatureSet) -> String {
    Sha256::digest(features.manifest().canonical().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn fixture_card(features: &FeatureSet, sha: &str) -> serde_json::Value {
    let mut card: serde_json::Value =
        serde_json::from_slice(&std::fs::read(Path::new(FIXTURE).join("model.json")).unwrap())
            .unwrap();
    card["features"] = serde_json::json!(features.manifest().names().collect::<Vec<_>>());
    card["feature_manifest_sha256"] = serde_json::json!(sha);
    card["required_features"] = serde_json::json!(["age_blocks", "liquidity_bnb"]);
    card["input_range"] = serde_json::json!({});
    card["model_id"] = serde_json::json!("fixture-laya-test");
    card
}

/// A numeric gate over the fixture ONNX graph patched to the shipped feature manifest.
fn base_gate(min_probability: f64, min_expected_value_bnb: f64) -> ModelSignal {
    let features = test_features();
    let sha = manifest_sha(&features);
    let dir = tempfile::tempdir().unwrap();
    let card = fixture_card(&features, &sha);
    std::fs::copy(
        Path::new(FIXTURE).join("model.onnx"),
        dir.path().join("model.onnx"),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("model.json"),
        serde_json::to_vec_pretty(&card).unwrap(),
    )
    .unwrap();
    let model = OnnxModel::load(dir.path(), &sha).unwrap();
    let scorer = Scorer::new(
        model,
        SignalConfig {
            min_probability,
            min_expected_value_bnb,
            required_features: vec!["age_blocks".into(), "liquidity_bnb".into()],
        },
    )
    .unwrap();
    ModelSignal::new(scorer, features).unwrap()
}

fn signal_with_laya(p: f64, min_win_probability: f64) -> ModelSignal {
    let veto = LayaVeto::new(advisor(Arc::new(FixedBackend::new(p))), min_win_probability).unwrap();
    base_gate(0.0, -1.0).with_laya(veto)
}

fn context_at_decision() -> (Context, Event) {
    let mut ctx = Context::new(ContextConfig::default());
    ctx.apply(&Event::PairCreated(Pair {
        pair: "pair_a".into(),
        token0: "0xtoken".into(),
        token1: WBNB.into(),
        factory: "factory".into(),
        block_number: 1,
        block_hash: "0x1".into(),
        tx_hash: "0xtx1".into(),
        log_index: 0,
        event_time_ms: T0,
        available_at_ms: T0,
        seq: 0,
    }))
    .unwrap();
    ctx.apply(&Event::PairEvent(PairEvent {
        pair: "pair_a".into(),
        kind: PairEventKind::Sync {
            reserve0: Amount(10u128.pow(24)),
            reserve1: Amount(10u128.pow(19)),
        },
        block_number: 2,
        block_hash: "0x2".into(),
        tx_hash: "0xtx2".into(),
        tx_index: 0,
        log_index: 0,
        event_time_ms: T0 + 1_000,
        available_at_ms: T0 + 1_000,
        seq: 1,
    }))
    .unwrap();
    ctx.apply(&Event::Snapshot(TokenSnapshot {
        token: "0xtoken".into(),
        pair: "pair_a".into(),
        block_number: 3,
        bytecode_hash: "0xcode".into(),
        name: "Evil\u{0000}\nToken".into(),
        symbol: "TKN\u{007f}".into(),
        decimals: Some(18),
        total_supply: None,
        owner: None,
        creator: None,
        reserve_token: Amount(10u128.pow(24)),
        reserve_quote: Amount(10u128.pow(19)),
        lp_burned_share_bps: Some(10_000),
        sellable: Sellable::Yes,
        buy_tax_bps: Some(0),
        sell_tax_bps: Some(0),
        method: "simulate_v1".into(),
        event_time_ms: T0 + 2_000,
        available_at_ms: T0 + 2_000,
        seq: 2,
    }))
    .unwrap();
    let tick = Event::Tick {
        at_ms: T0 + 120_000,
    };
    ctx.apply(&tick).unwrap();
    (ctx, tick)
}

#[test]
fn feature_formatting_matches_python_six_significant_digits() {
    let cases: &[(Option<f64>, &str)] = &[
        (Some(0.0), "0"),
        (Some(-0.0), "-0"),
        (Some(1.0), "1"),
        (Some(0.5), "0.5"),
        (Some(123_456.0), "123456"),
        (Some(1_234_567.0), "1.23457e+06"),
        (Some(0.000_123_456), "0.000123456"),
        (Some(0.000_012_345_6), "1.23456e-05"),
        (Some(-0.007_523_421_455), "-0.00752342"),
        (Some(0.000_001_234_56), "1.23456e-06"),
        (Some(123.456_789), "123.457"),
        (Some(0.000_01), "1e-05"),
        (Some(999_999.5), "1e+06"),
        (Some(1_000_000.0), "1e+06"),
        (Some(0.000_1), "0.0001"),
        (Some(-0.000_123_5), "-0.0001235"),
        (Some(2.5), "2.5"),
        (Some(f64::NAN), "missing"),
        (Some(f64::INFINITY), "missing"),
        (None, "missing"),
    ];
    for (value, want) in cases {
        assert_eq!(format_feature(*value), *want, "{value:?}");
    }
}

#[test]
fn untrusted_text_is_sanitized_and_capped_like_python() {
    assert_eq!(sanitize_text(None, 64), "<missing>");
    assert_eq!(sanitize_text(Some(""), 64), "<missing>");
    assert_eq!(sanitize_text(Some("  \u{200b}  "), 64), "<missing>");
    assert_eq!(sanitize_text(Some("Evil\u{0000}\nToken"), 64), "Evil Token");
    assert_eq!(sanitize_text(Some("TKN\u{007f}"), 64), "TKN");
    assert_eq!(sanitize_text(Some("  Hello   World  "), 64), "Hello World");
    let long = "A".repeat(100);
    assert_eq!(sanitize_text(Some(&long), 64), "A".repeat(64));
}

#[test]
fn rendered_state_matches_the_python_dataset_layout() {
    let state = render_state(
        Some("Evil\u{0000}\nToken"),
        Some("TKN\u{007f}"),
        "pair_a",
        1,
        &[
            ("age_blocks", Some(50.0)),
            ("liquidity_bnb", Some(0.5)),
            ("f2", None),
        ],
    );
    assert_eq!(
        state,
        "token_name=Evil Token; token_symbol=TKN; pair=pair_a; age_index=1; \
         features: age_blocks=50; liquidity_bnb=0.5; f2=missing"
    );
}

#[test]
fn advisor_caches_by_revision_and_state_and_reports_cached_calls() {
    let backend = Arc::new(FixedBackend::new(0.75));
    let advisor = LayaAdvisor::new(backend.clone(), config("rev-1", 100)).unwrap();
    assert_eq!(
        advisor.assess("state-a"),
        LayaAdvice::Scored {
            win_probability: 0.75,
            cached: false
        }
    );
    assert_eq!(
        advisor.assess("state-a"),
        LayaAdvice::Scored {
            win_probability: 0.75,
            cached: true
        }
    );
    assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        advisor.assess("state-b"),
        LayaAdvice::Scored {
            win_probability: 0.75,
            cached: false
        }
    );
    assert_eq!(backend.calls.load(Ordering::SeqCst), 2);
    assert_eq!(advisor.revision(), "rev-1");
    assert_eq!(advisor.config().timeout_ms, 100);
}

#[test]
fn errors_and_invalid_probabilities_become_cached_no_opinion() {
    let backend = Arc::new(ErrorBackend {
        calls: AtomicUsize::new(0),
    });
    let advisor = LayaAdvisor::new(backend.clone(), config("rev-1", 100)).unwrap();
    assert_eq!(
        advisor.assess("state"),
        LayaAdvice::NoOpinion("backend unavailable".into())
    );
    assert_eq!(
        advisor.assess("state"),
        LayaAdvice::NoOpinion("backend unavailable".into())
    );
    assert_eq!(backend.calls.load(Ordering::SeqCst), 1);

    for bad in [f64::NAN, f64::INFINITY, -0.01, 1.01] {
        let advisor =
            LayaAdvisor::new(Arc::new(FixedBackend::new(bad)), config("rev-1", 100)).unwrap();
        assert!(
            matches!(advisor.assess("state"), LayaAdvice::NoOpinion(_)),
            "{bad}"
        );
    }
}

#[test]
fn a_slow_backend_times_out_to_no_opinion_without_blocking_numeric_trading() {
    let advisor = Arc::new(
        LayaAdvisor::new(Arc::new(SlowBackend { sleep_ms: 300 }), config("rev-1", 10)).unwrap(),
    );
    let veto = LayaVeto::new(advisor, 0.9).unwrap();
    let started = Instant::now();
    let outcome = veto.check("state");
    let elapsed = started.elapsed();

    assert!(elapsed.as_millis() < 200, "timeout took {elapsed:?}");
    assert!(
        matches!(outcome, LayaVetoOutcome::NoOpinion { .. }),
        "{outcome:?}"
    );
    assert!(!outcome.is_veto());
    assert_eq!(outcome.describe(), "laya=no_opinion");
}

#[test]
fn veto_only_authority_never_approves_or_adds_a_buy() {
    let low = LayaVeto::new(advisor(Arc::new(FixedBackend::new(0.2))), 0.5).unwrap();
    let veto = low.check("state");
    assert_eq!(
        veto,
        LayaVetoOutcome::Veto {
            win_probability: 0.2,
            cached: false
        }
    );
    assert!(veto.is_veto());
    assert_eq!(
        veto.describe(),
        "laya=veto win_probability=0.200000 cached=false"
    );

    let high = LayaVeto::new(advisor(Arc::new(FixedBackend::new(0.8))), 0.5).unwrap();
    let allow = high.check("state");
    assert_eq!(
        allow,
        LayaVetoOutcome::Allow {
            win_probability: 0.8,
            cached: false
        }
    );
    assert!(!allow.is_veto());
    assert_eq!(
        allow.describe(),
        "laya=allow win_probability=0.800000 cached=false"
    );

    let edge = LayaVeto::new(advisor(Arc::new(FixedBackend::new(0.5))), 0.5).unwrap();
    assert!(matches!(edge.check("state"), LayaVetoOutcome::Allow { .. }));

    let failed = LayaVeto::new(
        advisor(Arc::new(ErrorBackend {
            calls: AtomicUsize::new(0),
        })),
        0.5,
    )
    .unwrap();
    let no = failed.check("state");
    assert!(matches!(no, LayaVetoOutcome::NoOpinion { .. }));
    assert!(!no.is_veto());
}

#[test]
fn model_signal_allows_the_numeric_buy_on_laya_failure_or_allow_but_vetoes_low_score() {
    let (ctx, tick) = context_at_decision();
    let mut allowed = signal_with_laya(0.8, 0.5);
    assert_eq!(allowed.model_id(), Some("fixture-laya-test"));
    assert!(
        allowed
            .identity()
            .contains("laya=rev-1 timeout_ms=100 backend=custom ")
    );
    assert!(allowed.identity().contains("min_win_probability=0.5"));
    let out = allowed.entries(&ctx, &tick);
    assert_eq!(out.len(), 1, "{out:?}");
    assert!(out[0].reason.contains("laya=allow"), "{}", out[0].reason);

    let (ctx, tick) = context_at_decision();
    let mut vetoed = signal_with_laya(0.1, 0.5);
    assert!(vetoed.entries(&ctx, &tick).is_empty());

    let (ctx, tick) = context_at_decision();
    let failed = LayaVeto::new(
        advisor(Arc::new(ErrorBackend {
            calls: AtomicUsize::new(0),
        })),
        0.5,
    )
    .unwrap();
    let mut fail_open = base_gate(0.0, -1.0).with_laya(failed);
    let out = fail_open.entries(&ctx, &tick);
    assert_eq!(out.len(), 1, "{out:?}");
    assert!(
        out[0].reason.contains("laya=no_opinion"),
        "{}",
        out[0].reason
    );

    let (ctx, tick) = context_at_decision();
    let high = LayaVeto::new(advisor(Arc::new(FixedBackend::new(0.99))), 0.5).unwrap();
    let mut hold = base_gate(1.1, 0.0).with_laya(high);
    assert!(
        hold.entries(&ctx, &tick).is_empty(),
        "a high Laya score must not approve a numeric hold"
    );
}

#[test]
fn model_signal_builds_the_state_from_point_in_time_text_and_features() {
    let backend = Arc::new(RecordingBackend {
        p: 0.9,
        states: Mutex::new(Vec::new()),
        revisions: Mutex::new(Vec::new()),
    });
    let shared = Arc::new(LayaAdvisor::new(backend.clone(), config("rev-7", 100)).unwrap());

    let mut gate = base_gate(0.0, -1.0).with_laya(LayaVeto::new(Arc::clone(&shared), 0.5).unwrap());
    let (ctx, tick) = context_at_decision();
    let out = gate.entries(&ctx, &tick);
    assert_eq!(out.len(), 1, "{out:?}");

    let states = backend.states.lock().unwrap().clone();
    assert_eq!(states.len(), 1);
    assert!(states[0].starts_with(
        "token_name=Evil Token; token_symbol=TKN; pair=pair_a; age_index=0; features: "
    ));
    assert!(states[0].contains("age_blocks=1;"), "{}", states[0]);
    assert!(states[0].contains("liquidity_bnb=10;"), "{}", states[0]);
    assert!(!states[0].contains("win"), "labels must never enter state");
    assert_eq!(*backend.revisions.lock().unwrap(), vec!["rev-7".to_owned()]);
    assert!(out[0].reason.contains("laya=allow"), "{}", out[0].reason);

    // The same point-in-time state on a fresh gate reuses the shared advisor cache.
    let mut gate2 = base_gate(0.0, -1.0).with_laya(LayaVeto::new(shared, 0.5).unwrap());
    let (ctx, tick) = context_at_decision();
    let out2 = gate2.entries(&ctx, &tick);
    assert_eq!(out2.len(), 1);
    assert!(out2[0].reason.contains("cached=true"), "{}", out2[0].reason);
    assert_eq!(backend.states.lock().unwrap().len(), 1);
}

fn serve_once(
    status_line: &'static str,
    response: serde_json::Value,
) -> (String, std::thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
            let lower = line.to_ascii_lowercase();
            if let Some(value) = lower.strip_prefix("content-length:") {
                content_length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0u8; content_length];
        reader.read_exact(&mut body).unwrap();
        let json = serde_json::to_string(&response).unwrap();
        let reply = format!(
            "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{json}",
            json.len()
        );
        writer.write_all(reply.as_bytes()).unwrap();
        String::from_utf8(body).unwrap()
    });
    (url, handle)
}

#[test]
fn http_backend_posts_the_outcome_question_and_reads_the_win_probability() {
    let (url, handle) = serve_once(
        "HTTP/1.1 200 OK",
        serde_json::json!({
            "model": "fixture",
            "answers": {
                "outcome": {
                    "type": "choice",
                    "choice": "win",
                    "probabilities": {"win": 0.73, "loss": 0.2, "unsellable": 0.07}
                }
            },
            "usage": {"input_tokens": 1, "output_tokens": 0}
        }),
    );
    let backend = LayaHttpBackend::new(&url, 500).unwrap();
    assert_eq!(backend.endpoint(), format!("{url}/v1/systemone"));
    assert_eq!(backend.identity(), format!("http={url}/v1/systemone"));
    let advisor = LayaAdvisor::new(Arc::new(backend), config("rev-http", 500)).unwrap();
    assert_eq!(
        advisor.assess("token_name=Token; token_symbol=TKN"),
        LayaAdvice::Scored {
            win_probability: 0.73,
            cached: false
        }
    );

    let body = handle.join().unwrap();
    let request: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(request["state"], "token_name=Token; token_symbol=TKN");
    assert_eq!(request["questions"]["outcome"], outcome_question());
    assert_eq!(request["questions"]["outcome"]["type"], "choice");
    assert_eq!(
        request["questions"]["outcome"]["criteria"]["win"],
        "the standard buy and exits closed with positive net BNB"
    );
}

#[test]
fn http_backend_rejects_bad_urls_and_maps_http_errors_to_no_opinion() {
    for bad in [
        "",
        "ftp://127.0.0.1:8000",
        "https://127.0.0.1:8000",
        "http://user:pass@127.0.0.1:8000",
        "http://127.0.0.1:8000?x=1",
        "http://127.0.0.1:8000#frag",
        "http://127.0.0.1:8000/a b",
    ] {
        assert!(LayaHttpBackend::new(bad, 100).is_err(), "{bad}");
    }
    assert!(LayaHttpBackend::new("http://127.0.0.1:8000", 0).is_err());
    assert_eq!(
        LayaHttpBackend::new("http://127.0.0.1:8000/v1/systemone", 100)
            .unwrap()
            .endpoint(),
        "http://127.0.0.1:8000/v1/systemone"
    );

    let (url, handle) = serve_once("HTTP/1.1 500 Internal Server Error", serde_json::json!({}));
    let advisor = LayaAdvisor::new(
        Arc::new(LayaHttpBackend::new(&url, 200).unwrap()),
        config("rev-err", 200),
    )
    .unwrap();
    assert!(matches!(advisor.assess("state"), LayaAdvice::NoOpinion(_)));
    let _ = handle.join().unwrap();

    let (url, handle) = serve_once(
        "HTTP/1.1 200 OK",
        serde_json::json!({"answers": {"outcome": {"probabilities": {}}}}),
    );
    let advisor = LayaAdvisor::new(
        Arc::new(LayaHttpBackend::new(&url, 200).unwrap()),
        config("rev-missing", 200),
    )
    .unwrap();
    assert!(matches!(advisor.assess("state"), LayaAdvice::NoOpinion(_)));
    let _ = handle.join().unwrap();
}
