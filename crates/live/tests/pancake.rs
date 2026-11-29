#![allow(clippy::unwrap_used)]
//! The executor against an in-memory chain: what it signs, what it refuses, and that nothing is
//! sent when a check fails. No test here can reach a network.

mod common;

use bot_core::Side;
use common::{Bed, Fake, NOW, SELL, SPEND, SendMode, approved, decode};
use live::pancake::{self, Kind};
use live::{
    Executor, Journal, LiveConfig, Order, State, Step, Submission, SubmitError, intent_key,
};

fn buy_order<'a>(
    intent: &'a bot_core::OrderIntent,
    decision: &'a bot_core::RiskDecision,
    tax_bps: u32,
) -> Order<'a> {
    Order {
        intent,
        decision,
        step: Step::Swap,
        tax_bps,
    }
}

fn refusal(e: SubmitError) -> live::Refusal {
    match e {
        SubmitError::Refused(r) => r,
        other => panic!("expected a refusal, got {other}"),
    }
}

async fn try_start(
    bed: &Bed,
    cfg: LiveConfig,
    reader: Fake,
    submitter: Fake,
) -> Result<common::TestExecutor, live::Refusal> {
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

#[tokio::test]
async fn buy_is_signed_by_the_wallet_for_the_router_with_a_derived_minimum() {
    let bed = Bed::new();
    let mut ex = bed.executor().await;
    let intent = bed.intent(Side::Buy, SPEND, 1);
    let d = approved();

    let sent = ex.submit(&buy_order(&intent, &d, 0)).await.unwrap();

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
    let d = approved();
    ex.submit(&buy_order(&intent, &d, 1000)).await.unwrap();
    let (rb, rt) = bed.chain.with(|s| (s.reserve_bnb, s.reserve_token));
    let taxed = pancake::quote(true, SPEND, rb, rt, 1000, 500, 0).unwrap();
    let tx = decode(&bed.chain.sends()[0]);
    assert_eq!(&tx.data[4..36], &pancake::word_u(taxed.min_out));

    // a second intent whose own minimum is stricter than the derived one
    ex.journal_mut()
        .append(live::nonce::Record::new(
            &intent_key(&intent, "swap"),
            State::Confirmed,
            NOW,
        ))
        .unwrap();
    bed.chain.with(|s| s.mined_count = 1);
    intent.input_cursor.seq = 2;
    intent.min_receive = bot_core::Amount(taxed.min_out + 1);
    ex.submit(&buy_order(&intent, &d, 1000)).await.unwrap();
    let tx = decode(&bed.chain.sends()[1]);
    assert_eq!(&tx.data[4..36], &pancake::word_u(taxed.min_out + 1));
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
    stale.gate_token = "00".into();
    assert_eq!(
        try_start(&bed, stale, bed.chain.clone(), bed.chain.clone())
            .await
            .err()
            .unwrap()
            .code,
        "disabled"
    );

    // the configured address is funded, but the key that unlocked is another one
    let other =
        bed.config_with(|c| c.wallet_address = "0x1111111111111111111111111111111111111111".into());
    assert_eq!(
        try_start(&bed, other, bed.chain.clone(), bed.chain.clone())
            .await
            .err()
            .unwrap()
            .code,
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
            Box::new(|b| {
                b.chain
                    .with(|s| s.pair = live::Address::from_bytes([9; 20]))
            }),
            "reserves",
        ),
    ];
    for (name, spend, tweak, code) in cases {
        let bed = Bed::new();
        let mut ex = bed.executor().await;
        let mut intent = bed.intent(Side::Buy, spend, 1);
        if name == "pair is not the factory's" {
            intent.pair = live::Address::from_bytes([0xcc; 20]).to_lower_hex();
        }
        tweak(&bed);
        let d = approved();

        let r = refusal(ex.submit(&buy_order(&intent, &d, 0)).await.unwrap_err());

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
async fn expired_unapproved_and_duplicate_intents_are_refused() {
    let bed = Bed::new();
    let mut ex = bed.executor().await;
    let mut intent = bed.intent(Side::Buy, SPEND, 1);
    intent.expiry_ms = NOW + 1_000;
    let d = approved();
    assert_eq!(
        refusal(ex.submit(&buy_order(&intent, &d, 0)).await.unwrap_err()).code,
        "expired"
    );

    let intent = bed.intent(Side::Buy, SPEND, 2);
    let mut denied = approved();
    denied.approved = false;
    assert_eq!(
        refusal(
            ex.submit(&buy_order(&intent, &denied, 0))
                .await
                .unwrap_err()
        )
        .code,
        "risk"
    );

    let intent = bed.intent(Side::Buy, SPEND, 3);
    ex.submit(&buy_order(&intent, &d, 0)).await.unwrap();
    // the same decision delivered again is a duplicate, not a second send
    assert_eq!(
        refusal(ex.submit(&buy_order(&intent, &d, 0)).await.unwrap_err()).code,
        "duplicate"
    );
    assert_eq!(bed.chain.sends().len(), 1);
    // and while it is unresolved nothing else is signed
    let next = bed.intent(Side::Buy, SPEND, 4);
    assert_eq!(
        refusal(ex.submit(&buy_order(&next, &d, 0)).await.unwrap_err()).code,
        "busy"
    );
    assert_eq!(bed.chain.sends().len(), 1);
}

#[tokio::test]
async fn kill_switch_stops_buys_but_not_sells() {
    let bed = Bed::new();
    let mut ex = bed.executor().await;
    bed.kill().set(NOW, "test").unwrap();
    let d = approved();

    let buy = bed.intent(Side::Buy, SPEND, 1);
    assert_eq!(
        refusal(ex.submit(&buy_order(&buy, &d, 0)).await.unwrap_err()).code,
        "kill_switch"
    );
    assert!(bed.chain.sends().is_empty());

    bed.chain.with(|s| {
        s.token_balance = SELL;
        s.allowance = SELL;
    });
    let sell = bed.intent(Side::Sell, SELL, 2);
    ex.submit(&buy_order(&sell, &d, 0)).await.unwrap();
    assert_eq!(bed.chain.sends().len(), 1);
}

#[tokio::test]
async fn approval_is_for_the_exact_sell_amount_and_the_swap_needs_it() {
    let bed = Bed::new();
    let mut ex = bed.executor().await;
    bed.chain.with(|s| s.token_balance = SELL);
    let sell = bed.intent(Side::Sell, SELL, 1);
    let d = approved();

    // no allowance yet: the swap is refused
    let swap = Order {
        intent: &sell,
        decision: &d,
        step: Step::Swap,
        tax_bps: 0,
    };
    assert_eq!(
        refusal(ex.submit(&swap).await.unwrap_err()).code,
        "allowance"
    );
    assert!(bed.chain.sends().is_empty());

    let sell = bed.intent(Side::Sell, SELL, 2);
    let approve = Order {
        intent: &sell,
        decision: &d,
        step: Step::Approve,
        tax_bps: 0,
    };
    ex.submit(&approve).await.unwrap();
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
    let d = approved();
    let sell = bed.intent(Side::Sell, SELL, 1);
    ex.submit(&buy_order(&sell, &d, 0)).await.unwrap();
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
    let approve = Order {
        intent: &buy,
        decision: &d,
        step: Step::Approve,
        tax_bps: 0,
    };
    assert_eq!(
        refusal(ex.submit(&approve).await.unwrap_err()).code,
        "intent"
    );
}

#[tokio::test]
async fn selling_more_than_the_wallet_holds_is_refused() {
    let bed = Bed::new();
    let mut ex = bed.executor().await;
    bed.chain.with(|s| s.token_balance = SELL - 1);
    let d = approved();
    let sell = bed.intent(Side::Sell, SELL, 1);
    assert_eq!(
        refusal(ex.submit(&buy_order(&sell, &d, 0)).await.unwrap_err()).code,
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
    let d = approved();

    let err = ex.submit(&buy_order(&intent, &d, 0)).await.unwrap_err();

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
    let d = approved();
    ex.submit(&buy_order(&intent, &d, 0)).await.unwrap();
    let e = ex.journal().get(&intent_key(&intent, "swap")).unwrap();
    assert_eq!(e.mode.as_deref(), Some("private"));
    assert!(bed.chain.sends().is_empty());
    assert_eq!(private.sends().len(), 1);
}
