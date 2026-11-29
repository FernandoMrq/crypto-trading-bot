#![allow(clippy::unwrap_used)]
//! The executor against an in-memory chain: what it signs, what it refuses, and that nothing is
//! sent when a check fails. No test here can reach a network.

mod common;

use bot_core::{Amount, OrderIntent, RiskDecision, Sellable, Side, TokenSnapshot};
use common::{Bed, Fake, NOW, SELL, SPEND, SendMode, TestExecutor, approved, decode, hex_hash};
use live::pancake::{self, Kind};
use live::{
    Address, Executor, Journal, LiveConfig, Order, State, Step, Submission, SubmitError, Submitted,
    intent_key,
};

fn order<'a>(
    intent: &'a OrderIntent,
    decision: &'a RiskDecision,
    step: Step,
    tax_bps: u32,
) -> Order<'a> {
    Order {
        intent,
        decision,
        step,
        snapshot: None,
        tax_bps,
    }
}

/// Submits `step` of `intent` with an approved decision for exactly that intent.
async fn send(
    ex: &mut TestExecutor,
    intent: &OrderIntent,
    step: Step,
    tax_bps: u32,
) -> Result<Submitted, SubmitError> {
    let d = approved(intent);
    ex.submit(&order(intent, &d, step, tax_bps)).await
}

fn refusal(e: SubmitError) -> live::Refusal {
    match e {
        SubmitError::Refused(r) => r,
        other => panic!("expected a refusal, got {other}"),
    }
}

fn snapshot(token: &Address, buy: Option<u32>, sell: Option<u32>) -> TokenSnapshot {
    TokenSnapshot {
        token: token.to_lower_hex(),
        pair: String::new(),
        block_number: 1,
        bytecode_hash: String::new(),
        name: String::new(),
        symbol: String::new(),
        decimals: Some(18),
        total_supply: None,
        owner: None,
        creator: None,
        reserve_token: Amount(0),
        reserve_quote: Amount(0),
        lp_burned_share_bps: None,
        sellable: Sellable::Yes,
        buy_tax_bps: buy,
        sell_tax_bps: sell,
        method: "sim".into(),
        event_time_ms: NOW,
        available_at_ms: NOW,
        seq: 1,
    }
}

async fn try_start(
    bed: &Bed,
    cfg: LiveConfig,
    reader: Fake,
    submitter: Fake,
) -> Result<TestExecutor, live::Refusal> {
    Executor::start_with(
        cfg,
        bed.wallet(),
        reader,
        submitter,
        bed.clock.clone(),
        bed.kill(),
        Journal::open(&bed.journal_dir()).unwrap(),
        Fake::anchors(),
    )
    .await
}

fn min_out_sent(bed: &Bed, i: usize) -> Vec<u8> {
    decode(&bed.chain.sends()[i]).data[4..36].to_vec()
}

#[tokio::test]
async fn buy_is_signed_by_the_wallet_for_the_router_with_a_derived_minimum() {
    let bed = Bed::new();
    let mut ex = bed.executor().await;
    let intent = bed.intent(Side::Buy, SPEND, 1);

    let sent = send(&mut ex, &intent, Step::Swap, 0).await.unwrap();

    assert_eq!((sent.nonce, sent.mode), (0, Submission::Public));
    let raws = bed.chain.sends();
    assert_eq!(raws.len(), 1);
    let tx = decode(&raws[0]);
    assert_eq!(tx.sender, bed.wallet_address);
    assert_eq!(
        (tx.chain_id, tx.nonce, tx.value, tx.to),
        (56, 0, SPEND, pancake::router())
    );
    // the allowlist re-reads the calldata: recipient is the wallet, path WBNB -> token
    let draft = pancake::Draft {
        kind: Kind::Buy,
        to: tx.to,
        value: tx.value,
        data: tx.data.clone(),
        gas_limit: tx.gas_limit,
    };
    let decoded = pancake::check(&draft, &bed.wallet_address, &bed.token()).unwrap();
    assert_eq!(
        decoded.deadline_secs,
        u64::try_from(intent.expiry_ms / 1000).unwrap()
    );
    let (rb, rt) = bed.chain.with(|s| (s.reserve_bnb, s.reserve_token));
    let q = pancake::quote(true, SPEND, rb, rt, 0, 500, 0).unwrap();
    assert_eq!(decoded.min_out, q.min_out);
    let e = ex.journal().get(&intent_key(&intent, "swap")).unwrap();
    assert_eq!(
        (e.state, e.mode.as_deref(), e.nonce),
        (State::Submitted, Some("public"), Some(0))
    );
    assert_eq!(e.plan.as_ref().unwrap()["min_out"], q.min_out.to_string());
}

#[tokio::test]
async fn token_tax_and_a_stricter_intent_minimum_raise_the_bound() {
    let bed = Bed::new();
    let mut ex = bed.executor().await;
    let mut intent = bed.intent(Side::Buy, SPEND, 1);
    send(&mut ex, &intent, Step::Swap, 300).await.unwrap();
    let (rb, rt) = bed.chain.with(|s| (s.reserve_bnb, s.reserve_token));
    let taxed = pancake::quote(true, SPEND, rb, rt, 300, 500, 0).unwrap();
    assert_eq!(min_out_sent(&bed, 0), pancake::word_u(taxed.min_out));

    // a second intent, once the first is mined, whose own minimum is stricter than the derived one
    bed.chain
        .mine(&hex_hash(&bed.chain.sends()[0]), true, vec![]);
    ex.reconcile().await.unwrap();
    intent.input_cursor.seq = 2;
    intent.min_receive = Amount(taxed.min_out + 1);
    send(&mut ex, &intent, Step::Swap, 300).await.unwrap();
    assert_eq!(min_out_sent(&bed, 1), pancake::word_u(taxed.min_out + 1));
}

#[tokio::test]
async fn a_measured_tax_wins_over_a_larger_caller_value() {
    let bed = Bed::new();
    let mut ex = bed.executor().await;
    let intent = bed.intent(Side::Buy, SPEND, 1);
    let d = approved(&intent);
    let snap = snapshot(&bed.token(), Some(100), Some(300));

    ex.submit(&Order {
        snapshot: Some(&snap),
        ..order(&intent, &d, Step::Swap, 450)
    })
    .await
    .unwrap();

    let (rb, rt) = bed.chain.with(|s| (s.reserve_bnb, s.reserve_token));
    let measured = pancake::quote(true, SPEND, rb, rt, 300, 500, 0).unwrap();
    assert_eq!(min_out_sent(&bed, 0), pancake::word_u(measured.min_out));
}

#[tokio::test]
async fn a_tax_above_the_cap_or_a_snapshot_of_another_token_is_refused() {
    let bed = Bed::new();
    let mut ex = bed.executor().await;

    let i1 = bed.intent(Side::Buy, SPEND, 1);
    assert_eq!(
        refusal(send(&mut ex, &i1, Step::Swap, 501).await.unwrap_err()).code,
        "tax"
    );
    let i2 = bed.intent(Side::Buy, SPEND, 2);
    let d2 = approved(&i2);
    let high = snapshot(&bed.token(), Some(0), Some(600));
    let r = ex
        .submit(&Order {
            snapshot: Some(&high),
            ..order(&i2, &d2, Step::Swap, 0)
        })
        .await
        .unwrap_err();
    assert_eq!(refusal(r).code, "tax");
    let i3 = bed.intent(Side::Buy, SPEND, 3);
    let d3 = approved(&i3);
    let other = snapshot(&Address::from_bytes([1; 20]), Some(0), Some(0));
    let r = ex
        .submit(&Order {
            snapshot: Some(&other),
            ..order(&i3, &d3, Step::Swap, 0)
        })
        .await
        .unwrap_err();
    assert_eq!(refusal(r).code, "tax");
    assert!(bed.chain.sends().is_empty());
}

#[tokio::test]
async fn disabled_unapproved_and_mismatched_configs_refuse_to_start() {
    let bed = Bed::new();
    let shipped = LiveConfig::from_toml(include_str!("../../../config/live.toml")).unwrap();
    let r = try_start(&bed, shipped, bed.chain.clone(), bed.chain.clone())
        .await
        .err()
        .unwrap();
    assert_eq!(r.code, "disabled");
    assert!(r.to_string().contains("disabled"));

    let mut stale = bed.config();
    stale.gate_signature = "00".into();
    assert_eq!(
        try_start(&bed, stale, bed.chain.clone(), bed.chain.clone())
            .await
            .err()
            .unwrap()
            .code,
        "disabled"
    );

    // a cap raised after the approval
    let mut raised = bed.config();
    raised.max_spend_per_trade_wei += 1;
    assert_eq!(
        try_start(&bed, raised, bed.chain.clone(), bed.chain.clone())
            .await
            .err()
            .unwrap()
            .code,
        "disabled"
    );

    // an approved config whose journal is elsewhere than the journal handed in
    let moved = bed.config_with(|c| c.journal_dir = "/tmp/not-this-journal".into());
    assert_eq!(
        try_start(&bed, moved, bed.chain.clone(), bed.chain.clone())
            .await
            .err()
            .unwrap()
            .code,
        "config"
    );

    // the configured address is funded, but the key that unlocked is another one: it cannot even
    // approve such a config
    let text = common::CONFIG
        .replace("WALLET", "0x1111111111111111111111111111111111111111")
        .replace("JOURNAL", "/tmp/j")
        .replace("KILL", "/tmp/k");
    let other = LiveConfig::from_toml(&text).unwrap();
    assert_eq!(
        live::approve(&other, &bed.wallet()).unwrap_err().code,
        "wallet"
    );
}

#[tokio::test]
async fn wrong_chain_or_bytecode_refuses_to_start() {
    let bed = Bed::new();
    bed.chain.with(|s| s.chain_id = 97);
    let r = try_start(&bed, bed.config(), bed.chain.clone(), bed.chain.clone())
        .await
        .err()
        .unwrap();
    assert_eq!(r.code, "chain");
    bed.chain.with(|s| s.chain_id = 56);

    // a private endpoint on another chain
    let other = Fake::new(bed.wallet_address);
    other.with(|s| s.chain_id = 1);
    let r = try_start(&bed, bed.config(), bed.chain.clone(), other)
        .await
        .err()
        .unwrap();
    assert_eq!(r.code, "chain");

    bed.chain.with(|s| {
        s.code
            .insert(pancake::router().to_lower_hex(), b"evil router".to_vec());
    });
    let r = try_start(&bed, bed.config(), bed.chain.clone(), bed.chain.clone())
        .await
        .err()
        .unwrap();
    assert!(r.to_string().contains("router bytecode"));

    // the production anchors are the mainnet hashes, which the fake chain does not have
    let r = Executor::start(
        bed.config(),
        bed.wallet(),
        bed.chain.clone(),
        bed.chain.clone(),
        bed.clock.clone(),
        bed.kill(),
        Journal::open(&bed.journal_dir()).unwrap(),
    )
    .await
    .err()
    .unwrap();
    assert_eq!(r.code, "chain");
}

#[tokio::test]
async fn every_failed_check_sends_nothing_and_journals_its_reason() {
    type Tweak = Box<dyn Fn(&Bed)>;
    let cases: Vec<(&str, u128, Tweak, &str)> = vec![
        ("cap", SPEND + 1, Box::new(|_| {}), "cap"),
        (
            "gas price",
            SPEND,
            Box::new(|b| b.chain.with(|s| s.gas_price = 6_000_000_000)),
            "gas",
        ),
        (
            "wallet balance",
            SPEND,
            Box::new(|b| b.chain.with(|s| s.balance = 100_000_000_000_000_001)),
            "balance",
        ),
        (
            "gas reserve",
            SPEND,
            Box::new(|b| b.chain.with(|s| s.balance = 15_000_000_000_000_000)),
            "balance",
        ),
        (
            "simulation",
            SPEND,
            Box::new(|b| {
                b.chain.with(|s| {
                    s.sim_error = Some("execution reverted: INSUFFICIENT_OUTPUT_AMOUNT".into())
                })
            }),
            "simulation",
        ),
        (
            "foreign pending",
            SPEND,
            Box::new(|b| {
                b.chain.with(|s| {
                    s.pool.insert("0xfeed".into(), (0, vec![]));
                })
            }),
            "nonce",
        ),
        (
            "empty reserves",
            SPEND,
            Box::new(|b| b.chain.with(|s| s.reserve_token = 0)),
            "reserves",
        ),
        (
            "pair is not the factory's",
            SPEND,
            Box::new(|b| b.chain.with(|s| s.pair = Address::from_bytes([9; 20]))),
            "reserves",
        ),
    ];
    for (name, spend, tweak, code) in cases {
        let bed = Bed::new();
        let mut ex = bed.executor().await;
        let mut intent = bed.intent(Side::Buy, spend, 1);
        if name == "pair is not the factory's" {
            intent.pair = Address::from_bytes([0xcc; 20]).to_lower_hex();
        }
        tweak(&bed);

        let r = refusal(send(&mut ex, &intent, Step::Swap, 0).await.unwrap_err());

        assert_eq!(r.code, code, "{name}: {r}");
        assert!(bed.chain.sends().is_empty(), "{name} sent a transaction");
        let e = ex.journal().get(&intent_key(&intent, "swap")).unwrap();
        assert_eq!(e.state, State::Failed, "{name}");
        assert!(
            e.reason.as_deref().unwrap().starts_with(code),
            "{name}: {:?}",
            e.reason
        );
    }
}

#[tokio::test]
async fn a_swap_gas_price_leaves_room_under_the_cap_for_its_cancel() {
    let bed = Bed::new();
    let cap = bed.config().swap_gas_price_cap();
    bed.chain.with(|s| s.gas_price = cap + 1);
    let mut ex = bed.executor().await;
    let r = refusal(
        send(&mut ex, &bed.intent(Side::Buy, SPEND, 1), Step::Swap, 0)
            .await
            .unwrap_err(),
    );
    assert_eq!(r.code, "gas");

    // at the swap cap it is sent, and the cancel's bump still fits max_gas_price_wei
    bed.chain.with(|s| s.gas_price = cap);
    let intent = bed.intent(Side::Buy, SPEND, 2);
    send(&mut ex, &intent, Step::Swap, 0).await.unwrap();
    bed.clock.advance(60_000 + live::reconcile::GRACE_MS + 1);
    let cancel = ex.cancel(&intent_key(&intent, "swap")).await.unwrap();
    assert_eq!(cancel.nonce, 0);
}

#[tokio::test]
async fn expired_unapproved_misbound_and_duplicate_intents_are_refused() {
    let bed = Bed::new();
    let mut ex = bed.executor().await;
    let mut intent = bed.intent(Side::Buy, SPEND, 1);
    intent.expiry_ms = NOW + 1_000;
    assert_eq!(
        refusal(send(&mut ex, &intent, Step::Swap, 0).await.unwrap_err()).code,
        "expired"
    );

    let intent = bed.intent(Side::Buy, SPEND, 2);
    let mut denied = approved(&intent);
    denied.approved = false;
    assert_eq!(
        refusal(
            ex.submit(&order(&intent, &denied, Step::Swap, 0))
                .await
                .unwrap_err()
        )
        .code,
        "risk"
    );

    // an approved decision for one intent cannot carry another, even a smaller one
    let reviewed = bed.intent(Side::Buy, SPEND / 2, 5);
    let decision = approved(&reviewed);
    let other = bed.intent(Side::Buy, SPEND, 5);
    assert_eq!(
        refusal(
            ex.submit(&order(&other, &decision, Step::Swap, 0))
                .await
                .unwrap_err()
        )
        .code,
        "risk"
    );
    assert!(bed.chain.sends().is_empty());

    let intent = bed.intent(Side::Buy, SPEND, 3);
    send(&mut ex, &intent, Step::Swap, 0).await.unwrap();
    // the same decision delivered again is a duplicate, not a second send
    assert_eq!(
        refusal(send(&mut ex, &intent, Step::Swap, 0).await.unwrap_err()).code,
        "duplicate"
    );
    assert_eq!(bed.chain.sends().len(), 1);
    // and while it is unresolved nothing else is signed
    let next = bed.intent(Side::Buy, SPEND, 4);
    assert_eq!(
        refusal(send(&mut ex, &next, Step::Swap, 0).await.unwrap_err()).code,
        "busy"
    );
    assert_eq!(bed.chain.sends().len(), 1);
}

#[tokio::test]
async fn an_intent_living_too_long_or_with_an_absurd_expiry_is_refused_without_panic() {
    let bed = Bed::new();
    let mut ex = bed.executor().await;
    for (seq, expiry, code) in [
        (1, NOW + 60_001, "ttl"),
        (2, i64::MAX, "ttl"),
        (3, i64::MIN, "expired"),
    ] {
        let mut intent = bed.intent(Side::Buy, SPEND, seq);
        intent.expiry_ms = expiry;
        assert_eq!(
            refusal(send(&mut ex, &intent, Step::Swap, 0).await.unwrap_err()).code,
            code,
            "expiry {expiry}"
        );
    }
    assert!(bed.chain.sends().is_empty());
}

#[tokio::test]
async fn buys_stop_once_the_days_net_outflow_would_pass_the_daily_loss_cap() {
    let bed = Bed::new();
    let cfg = bed.config_with(|c| c.daily_loss_wei = u64::try_from(SPEND * 3 / 2).unwrap());
    let mut ex = bed.executor_with(cfg, bed.chain.clone(), None).await;
    send(&mut ex, &bed.intent(Side::Buy, SPEND, 1), Step::Swap, 0)
        .await
        .unwrap();
    bed.chain
        .mine(&hex_hash(&bed.chain.sends()[0]), true, vec![]);
    ex.reconcile().await.unwrap();

    let r = refusal(
        send(&mut ex, &bed.intent(Side::Buy, SPEND, 2), Step::Swap, 0)
            .await
            .unwrap_err(),
    );

    assert_eq!(r.code, "daily_loss");
    assert_eq!(bed.chain.sends().len(), 1);
    // sells are never stopped by the loss cap
    bed.chain.with(|s| {
        s.token_balance = SELL;
        s.allowance = SELL;
    });
    send(&mut ex, &bed.intent(Side::Sell, SELL, 3), Step::Swap, 0)
        .await
        .unwrap();
}

#[tokio::test]
async fn kill_switch_stops_buys_but_not_sells() {
    let bed = Bed::new();
    let mut ex = bed.executor().await;
    bed.kill().set(NOW, "test").unwrap();

    let buy = bed.intent(Side::Buy, SPEND, 1);
    assert_eq!(
        refusal(send(&mut ex, &buy, Step::Swap, 0).await.unwrap_err()).code,
        "kill_switch"
    );
    assert!(bed.chain.sends().is_empty());

    bed.chain.with(|s| {
        s.token_balance = SELL;
        s.allowance = SELL;
    });
    send(&mut ex, &bed.intent(Side::Sell, SELL, 2), Step::Swap, 0)
        .await
        .unwrap();
    assert_eq!(bed.chain.sends().len(), 1);
}

#[tokio::test]
async fn approval_is_for_the_exact_sell_amount_and_the_swap_needs_it() {
    let bed = Bed::new();
    let mut ex = bed.executor().await;
    bed.chain.with(|s| s.token_balance = SELL);

    // no allowance yet: the swap is refused
    let sell = bed.intent(Side::Sell, SELL, 1);
    assert_eq!(
        refusal(send(&mut ex, &sell, Step::Swap, 0).await.unwrap_err()).code,
        "allowance"
    );
    assert!(bed.chain.sends().is_empty());

    let sell = bed.intent(Side::Sell, SELL, 2);
    send(&mut ex, &sell, Step::Approve, 0).await.unwrap();
    let tx = decode(&bed.chain.sends()[0]);
    assert_eq!((tx.to, tx.value), (bed.token(), 0));
    assert_eq!(&tx.data[..4], &pancake::SEL_APPROVE);
    assert_eq!(&tx.data[4..36], &pancake::word_a(&pancake::router()));
    assert_eq!(
        &tx.data[36..],
        &pancake::word_u(SELL),
        "exact amount, never unlimited"
    );
}

#[tokio::test]
async fn sell_pays_the_wallet_and_a_buy_cannot_ask_for_an_approval() {
    let bed = Bed::new();
    let mut ex = bed.executor().await;
    bed.chain.with(|s| {
        s.token_balance = SELL;
        s.allowance = SELL;
    });
    send(&mut ex, &bed.intent(Side::Sell, SELL, 1), Step::Swap, 0)
        .await
        .unwrap();
    let tx = decode(&bed.chain.sends()[0]);
    assert_eq!(
        (tx.sender, tx.to, tx.value),
        (bed.wallet_address, pancake::router(), 0)
    );
    let draft = pancake::Draft {
        kind: Kind::Sell,
        to: tx.to,
        value: 0,
        data: tx.data,
        gas_limit: tx.gas_limit,
    };
    // check() requires recipient == wallet and path token -> WBNB
    assert_eq!(
        pancake::check(&draft, &bed.wallet_address, &bed.token())
            .unwrap()
            .amount,
        SELL
    );

    let bed = Bed::new();
    let mut ex = bed.executor().await;
    let buy = bed.intent(Side::Buy, SPEND, 1);
    assert_eq!(
        refusal(send(&mut ex, &buy, Step::Approve, 0).await.unwrap_err()).code,
        "intent"
    );
}

#[tokio::test]
async fn selling_more_than_the_wallet_holds_is_refused() {
    let bed = Bed::new();
    let mut ex = bed.executor().await;
    bed.chain.with(|s| s.token_balance = SELL - 1);
    let sell = bed.intent(Side::Sell, SELL, 1);
    assert_eq!(
        refusal(send(&mut ex, &sell, Step::Swap, 0).await.unwrap_err()).code,
        "balance"
    );
}

#[tokio::test]
async fn a_failed_private_submission_never_falls_back_to_the_public_endpoint() {
    let bed = Bed::new();
    let private = Fake::new(bed.wallet_address);
    private.with(|s| s.send_mode = SendMode::Reject("private relay unavailable".into()));
    let cfg = bed.config_with(|c| c.submission = Submission::Private);
    let mut ex = bed.executor_with(cfg, private.clone(), None).await;
    let intent = bed.intent(Side::Buy, SPEND, 1);

    let err = send(&mut ex, &intent, Step::Swap, 0).await.unwrap_err();

    assert!(matches!(err, SubmitError::Uncertain { .. }), "{err}");
    assert_eq!(private.sends().len(), 1);
    assert!(
        bed.chain.sends().is_empty(),
        "the public endpoint saw a transaction"
    );
    assert_eq!(
        ex.journal()
            .get(&intent_key(&intent, "swap"))
            .unwrap()
            .state,
        State::Unknown
    );
}

#[tokio::test]
async fn a_private_submission_is_recorded_as_private() {
    let bed = Bed::new();
    let private = Fake::new(bed.wallet_address);
    let cfg = bed.config_with(|c| c.submission = Submission::Private);
    let mut ex = bed.executor_with(cfg, private.clone(), None).await;
    let intent = bed.intent(Side::Buy, SPEND, 1);
    send(&mut ex, &intent, Step::Swap, 0).await.unwrap();
    let e = ex.journal().get(&intent_key(&intent, "swap")).unwrap();
    assert_eq!(e.mode.as_deref(), Some("private"));
    assert!(bed.chain.sends().is_empty());
    assert_eq!(private.sends().len(), 1);
}

#[tokio::test]
async fn endpoint_urls_with_keys_never_reach_the_journal_or_the_error() {
    let bed = Bed::new();
    let leak = "error sending request for url (https://rpc.example/v1/FAKEKEY123?token=FAKEKEY456)";
    bed.chain
        .with(|s| s.send_mode = SendMode::Reject(leak.into()));
    let mut ex = bed.executor().await;
    let intent = bed.intent(Side::Buy, SPEND, 1);

    let err = send(&mut ex, &intent, Step::Swap, 0).await.unwrap_err();

    let reason = ex
        .journal()
        .get(&intent_key(&intent, "swap"))
        .unwrap()
        .reason
        .clone()
        .unwrap();
    for text in [reason, err.to_string()] {
        assert!(!text.contains("FAKEKEY"), "{text}");
        assert!(text.contains("https://rpc.example"), "{text}");
    }
    // a refusal built from a provider error is redacted too
    let bed2 = Bed::new();
    bed2.chain.with(|s| s.sim_error = Some(leak.into()));
    let mut ex2 = bed2.executor().await;
    let i2 = bed2.intent(Side::Buy, SPEND, 1);
    let r = refusal(send(&mut ex2, &i2, Step::Swap, 0).await.unwrap_err());
    assert!(!r.to_string().contains("FAKEKEY"), "{r}");
    let reason = ex2
        .journal()
        .get(&intent_key(&i2, "swap"))
        .unwrap()
        .reason
        .clone()
        .unwrap();
    assert!(!reason.contains("FAKEKEY"), "{reason}");
}
