#![allow(clippy::unwrap_used)]
//! Transaction lifecycle: crashes between every journal step, duplicate delivery, replacement,
//! finality, foreign nonce use, reverts, cancels and positions from receipts. All against the
//! in-memory chain.

mod common;

use bot_core::{OrderIntent, Side};
use common::{
    Bed, SELL, SPEND, SendMode, TestExecutor, approved, decode, hex_hash, transfer_log,
    withdrawal_log,
};
use live::{
    Journal, JournalError, Order, Outcome, State, Step, SubmitError, Submitted, intent_key,
    positions,
    reconcile::{FOREIGN, GRACE_MS, ReconcileError, balance_drift},
};

/// Submits the swap of `i` with an approved decision for exactly `i`.
async fn submit(ex: &mut TestExecutor, i: &OrderIntent) -> Result<Submitted, SubmitError> {
    let d = approved(i);
    ex.submit(&Order {
        intent: i,
        decision: &d,
        step: Step::Swap,
        snapshot: None,
        tax_bps: 0,
    })
    .await
}

fn code(e: SubmitError) -> &'static str {
    match e {
        SubmitError::Refused(r) => r.code,
        other => panic!("expected a refusal, got {other}"),
    }
}

fn only_hash(bed: &Bed) -> String {
    let sends = bed.chain.sends();
    assert_eq!(sends.len(), 1, "exactly one broadcast expected");
    hex_hash(&sends[0])
}

#[tokio::test]
async fn a_crash_at_every_journal_step_never_sends_an_intent_twice() {
    // steps: 1 prepared, 2 signed, 3 just before the send, 4 submitted. A budget of n lets n of
    // them happen and kills the process at the next.
    for budget in 0..=4usize {
        let bed = Bed::new();
        let intent = bed.intent(Side::Buy, SPEND, 1);
        let mut ex = bed
            .executor_with(bed.config(), bed.chain.clone(), Some(budget))
            .await;
        let first = submit(&mut ex, &intent).await;
        drop(ex);
        if budget < 4 {
            assert!(
                matches!(first, Err(SubmitError::Journal(JournalError::Crashed))),
                "budget {budget}"
            );
        } else {
            first.unwrap();
        }

        let mut ex = bed.executor().await; // the restart
        if budget == 0 {
            // nothing was journaled or sent: the intent was never started, so it may run now
            submit(&mut ex, &intent).await.unwrap();
            assert_eq!(bed.chain.sends().len(), 1);
            continue;
        }
        assert_eq!(
            code(submit(&mut ex, &intent).await.unwrap_err()),
            "duplicate",
            "budget {budget}"
        );
        let key = intent_key(&intent, "swap");
        let report = ex.reconcile().await.unwrap();
        assert_eq!(report.len(), 1);

        match budget {
            1 => {
                // never signed: closed, not retried
                assert_eq!(report[0].outcome, Outcome::Abandoned);
                assert_eq!(
                    ex.journal().get(&key).unwrap().reason.as_deref(),
                    Some("crashed_before_signing")
                );
                assert!(bed.chain.sends().is_empty());
            }
            2 => {
                // signed but never sent: it waits out its deadline, is never rebroadcast...
                assert_eq!(report[0].outcome, Outcome::Pending);
                assert!(bed.chain.sends().is_empty());
                assert_eq!(
                    code(
                        submit(&mut ex, &bed.intent(Side::Buy, SPEND, 2))
                            .await
                            .unwrap_err()
                    ),
                    "busy"
                );
                bed.clock.advance(60_000 + GRACE_MS + 1);
                assert_eq!(ex.reconcile().await.unwrap()[0].outcome, Outcome::Dropped);
                // ...and then its nonce serves the next intent
                let mut next = bed.intent(Side::Buy, SPEND, 2);
                next.expiry_ms = common::NOW + 60_000 + GRACE_MS + 1 + 60_000;
                let sent = submit(&mut ex, &next).await.unwrap();
                assert_eq!(sent.nonce, 0);
                assert_eq!(bed.chain.sends().len(), 1);
            }
            _ => {
                // sent (the `submitted` record may be missing): the chain decides
                assert_eq!(report[0].outcome, Outcome::Pending);
                let hash = only_hash(&bed);
                assert_eq!(
                    ex.journal().get(&key).unwrap().tx_hash.as_deref(),
                    Some(hash.as_str())
                );
                bed.chain.mine(&hash, true, vec![]);
                assert_eq!(ex.reconcile().await.unwrap()[0].outcome, Outcome::Confirmed);
                assert_eq!(ex.journal().get(&key).unwrap().state, State::Confirmed);
                assert_eq!(bed.chain.sends().len(), 1);
            }
        }
    }
}

#[tokio::test]
async fn a_lost_answer_is_reconciled_and_never_retried_blindly() {
    let bed = Bed::new();
    let intent = bed.intent(Side::Buy, SPEND, 1);
    bed.chain
        .with(|s| s.send_mode = SendMode::AcceptThenError("timeout".into()));
    let mut ex = bed.executor().await;

    let err = submit(&mut ex, &intent).await.unwrap_err();

    assert!(matches!(err, SubmitError::Uncertain { .. }));
    let key = intent_key(&intent, "swap");
    assert_eq!(ex.journal().get(&key).unwrap().state, State::Unknown);
    assert_eq!(
        code(submit(&mut ex, &intent).await.unwrap_err()),
        "duplicate"
    );
    assert_eq!(
        code(
            submit(&mut ex, &bed.intent(Side::Buy, SPEND, 2))
                .await
                .unwrap_err()
        ),
        "busy"
    );
    // the node did take it: reconciliation finds it and then its receipt
    assert_eq!(ex.reconcile().await.unwrap()[0].outcome, Outcome::Pending);
    assert_eq!(ex.journal().get(&key).unwrap().state, State::Submitted);
    bed.chain.mine(&only_hash(&bed), true, vec![]);
    assert_eq!(ex.reconcile().await.unwrap()[0].outcome, Outcome::Confirmed);
    assert_eq!(bed.chain.sends().len(), 1);
}

#[tokio::test]
async fn a_request_that_never_arrived_is_dropped_after_the_deadline_not_resent() {
    let bed = Bed::new();
    let intent = bed.intent(Side::Buy, SPEND, 1);
    bed.chain
        .with(|s| s.send_mode = SendMode::LoseRequest("connection reset".into()));
    let mut ex = bed.executor().await;
    submit(&mut ex, &intent).await.unwrap_err();

    assert_eq!(ex.reconcile().await.unwrap()[0].outcome, Outcome::Pending);
    bed.clock.advance(60_000 + GRACE_MS + 1);
    assert_eq!(ex.reconcile().await.unwrap()[0].outcome, Outcome::Dropped);
    assert_eq!(
        ex.journal()
            .get(&intent_key(&intent, "swap"))
            .unwrap()
            .reason
            .as_deref(),
        Some("dropped")
    );
    // the bot itself never retried: the one send attempt is the original
    assert_eq!(bed.chain.with(|s| s.sends.len()), 0);
}

#[tokio::test]
async fn duplicate_delivery_after_confirmation_changes_nothing() {
    let bed = Bed::new();
    let intent = bed.intent(Side::Buy, SPEND, 1);
    let mut ex = bed.executor().await;
    submit(&mut ex, &intent).await.unwrap();
    bed.chain.mine(&only_hash(&bed), true, vec![]);
    ex.reconcile().await.unwrap();

    for _ in 0..3 {
        assert_eq!(
            code(submit(&mut ex, &intent).await.unwrap_err()),
            "duplicate"
        );
    }

    assert_eq!(bed.chain.sends().len(), 1);
}

#[tokio::test]
async fn a_reverted_transaction_fails_without_retry_and_its_nonce_stays_used() {
    let bed = Bed::new();
    let intent = bed.intent(Side::Buy, SPEND, 1);
    let mut ex = bed.executor().await;
    submit(&mut ex, &intent).await.unwrap();
    bed.chain.mine(&only_hash(&bed), false, vec![]);

    assert_eq!(ex.reconcile().await.unwrap()[0].outcome, Outcome::Reverted);

    let e = ex.journal().get(&intent_key(&intent, "swap")).unwrap();
    assert_eq!(
        (e.state, e.reason.as_deref()),
        (State::Failed, Some("reverted"))
    );
    assert_eq!(e.fill.as_ref().unwrap()["success"], false);
    assert_eq!(
        code(submit(&mut ex, &intent).await.unwrap_err()),
        "duplicate"
    );
    let sent = submit(&mut ex, &bed.intent(Side::Buy, SPEND, 2))
        .await
        .unwrap();
    assert_eq!(sent.nonce, 1);
}

#[tokio::test]
async fn a_node_that_is_behind_the_journal_is_not_trusted_for_the_nonce() {
    let bed = Bed::new();
    let mut ex = bed.executor().await;
    submit(&mut ex, &bed.intent(Side::Buy, SPEND, 1))
        .await
        .unwrap();
    bed.chain.mine(&only_hash(&bed), true, vec![]);
    ex.reconcile().await.unwrap();
    bed.chain.with(|s| s.mined_count = 0); // a lagging endpoint answers with an old count

    let r = submit(&mut ex, &bed.intent(Side::Buy, SPEND, 2))
        .await
        .unwrap_err();

    assert_eq!(code(r), "nonce");
    assert_eq!(bed.chain.sends().len(), 1);
}

#[tokio::test]
async fn a_nonce_used_outside_the_journal_refuses_the_next_send() {
    let bed = Bed::new();
    let mut ex = bed.executor().await;
    submit(&mut ex, &bed.intent(Side::Buy, SPEND, 1))
        .await
        .unwrap();
    bed.chain.mine(&only_hash(&bed), true, vec![]);
    ex.reconcile().await.unwrap();
    // the journal expects nonce 1 next; the chain says 2: something else signed with this key
    bed.chain.with(|s| s.mined_count = 2);

    let r = submit(&mut ex, &bed.intent(Side::Buy, SPEND, 2))
        .await
        .unwrap_err();

    assert_eq!(code(r), "nonce");
    assert_eq!(bed.chain.sends().len(), 1);
}

#[tokio::test]
async fn a_receipt_counts_only_once_it_is_final() {
    let bed = Bed::new();
    let intent = bed.intent(Side::Buy, SPEND, 1);
    let mut ex = bed.executor().await;
    submit(&mut ex, &intent).await.unwrap();
    bed.chain.mine_unfinal(&only_hash(&bed), true, vec![]);

    // mined in the head block, nothing finalized: still pending, even long past the deadline
    bed.clock.advance(60_000 + GRACE_MS + 1);
    assert_eq!(ex.reconcile().await.unwrap()[0].outcome, Outcome::Pending);
    assert_eq!(
        ex.journal()
            .get(&intent_key(&intent, "swap"))
            .unwrap()
            .state,
        State::Submitted
    );
    // finalized but not yet confirm_blocks deep is not enough either
    bed.chain.with(|s| s.finalized = s.head);
    assert_eq!(ex.reconcile().await.unwrap()[0].outcome, Outcome::Pending);

    bed.chain.finalize();
    assert_eq!(ex.reconcile().await.unwrap()[0].outcome, Outcome::Confirmed);
}

#[tokio::test]
async fn a_nonce_taken_by_a_foreign_transaction_sets_the_kill_switch_and_stays_open() {
    let bed = Bed::new();
    let intent = bed.intent(Side::Buy, SPEND, 1);
    let key = intent_key(&intent, "swap");
    let mut ex = bed.executor().await;
    submit(&mut ex, &intent).await.unwrap();
    bed.chain.mine_foreign(0); // something not in the journal used nonce 0

    let r = ex.reconcile().await.unwrap();

    assert_eq!(r[0].outcome, Outcome::ForeignNonceUse);
    let e = ex.journal().get(&key).unwrap();
    assert!(e.state.is_open(), "{:?}", e.state);
    assert_eq!(e.reason.as_deref(), Some(FOREIGN));
    assert!(bed.kill().is_set());
    // a second run does not change its mind, and nothing new is signed meanwhile
    assert_eq!(
        ex.reconcile().await.unwrap()[0].outcome,
        Outcome::ForeignNonceUse
    );
    bed.chain.with(|s| {
        s.token_balance = SELL;
        s.allowance = SELL;
    });
    assert_eq!(
        code(
            submit(&mut ex, &bed.intent(Side::Sell, SELL, 2))
                .await
                .unwrap_err()
        ),
        "busy"
    );
}

#[tokio::test]
async fn reconciliation_checks_the_chain_id_before_anything_else() {
    let bed = Bed::new();
    let intent = bed.intent(Side::Buy, SPEND, 1);
    {
        let mut ex = bed.executor().await;
        submit(&mut ex, &intent).await.unwrap();
    }
    bed.chain.mine(&only_hash(&bed), true, vec![]);
    bed.chain.with(|s| s.chain_id = 97);
    let mut journal = Journal::open(&bed.journal_dir()).unwrap();

    let r = live::reconcile(
        &mut journal,
        &bed.chain,
        &bed.wallet_address,
        &bed.kill(),
        15,
        common::NOW,
    )
    .await;

    assert!(matches!(r, Err(ReconcileError::Chain(97))), "{r:?}");
    assert_eq!(
        journal.get(&intent_key(&intent, "swap")).unwrap().state,
        State::Submitted
    );
}

#[tokio::test]
async fn a_stuck_transaction_is_cancelled_by_a_self_transfer_under_the_gas_cap() {
    let bed = Bed::new();
    let intent = bed.intent(Side::Buy, SPEND, 1);
    let key = intent_key(&intent, "swap");
    let mut ex = bed.executor().await;
    submit(&mut ex, &intent).await.unwrap();
    let first = decode(&bed.chain.sends()[0]);

    // before the deadline nothing may be cancelled
    assert_eq!(code(ex.cancel(&key).await.unwrap_err()), "cancel");

    bed.clock.advance(60_000 + GRACE_MS + 1);
    assert_eq!(ex.reconcile().await.unwrap()[0].outcome, Outcome::Stuck);
    let cancel = ex.cancel(&key).await.unwrap();
    assert_eq!(cancel.nonce, 0);
    let tx = decode(&bed.chain.sends()[1]);
    assert_eq!(
        (tx.sender, tx.to, tx.value, tx.nonce),
        (bed.wallet_address, bed.wallet_address, 0, 0)
    );
    assert!(tx.data.is_empty() && tx.gas_limit == 21_000);
    assert!(
        tx.gas_price > first.gas_price,
        "a replacement must outbid the original"
    );
    assert_eq!(code(ex.cancel(&key).await.unwrap_err()), "duplicate");

    // the cancel is mined, the original can never land
    bed.chain.mine(&cancel.tx_hash, true, vec![]);
    let r = ex.reconcile().await.unwrap();
    assert!(
        r.iter()
            .any(|x| x.key == format!("{key}:cancel") && x.outcome == Outcome::Confirmed)
    );
    assert!(
        r.iter()
            .any(|x| x.key == key && x.outcome == Outcome::Replaced(Some(format!("{key}:cancel"))))
    );
    assert!(!bed.kill().is_set());
    let mut next = bed.intent(Side::Buy, SPEND, 2);
    next.expiry_ms = bed.clock.0.load(std::sync::atomic::Ordering::SeqCst) + 60_000;
    assert_eq!(submit(&mut ex, &next).await.unwrap().nonce, 1);
}

#[tokio::test]
async fn a_cancel_that_would_exceed_the_gas_cap_is_refused() {
    let bed = Bed::new();
    let intent = bed.intent(Side::Buy, SPEND, 1);
    let key = intent_key(&intent, "swap");
    let mut ex = bed.executor().await;
    submit(&mut ex, &intent).await.unwrap();
    bed.clock.advance(60_000 + GRACE_MS + 1);
    // the market's gas price moved above the cap since the swap was sent
    bed.chain.with(|s| s.gas_price = 5_000_000_001);

    assert_eq!(code(ex.cancel(&key).await.unwrap_err()), "gas");

    assert_eq!(bed.chain.sends().len(), 1);
}

#[tokio::test]
async fn receipts_give_the_actual_fill_and_positions_and_drift() {
    let bed = Bed::new();
    let (token, me) = (bed.token(), bed.wallet_address);
    let other = live::Address::from_bytes([0xdd; 20]);
    let mut ex = bed.executor().await;

    // a buy that delivers 7.77e15 tokens to the wallet (a transfer to someone else does not count)
    let buy = bed.intent(Side::Buy, SPEND, 1);
    submit(&mut ex, &buy).await.unwrap();
    bed.chain.mine(
        &only_hash(&bed),
        true,
        vec![
            transfer_log(&token, &other, &me, 7_770_000_000_000_000),
            transfer_log(&token, &other, &other, 5),
        ],
    );
    // the kill switch does not stop reconciliation
    bed.kill().set(common::NOW, "test").unwrap();
    ex.reconcile().await.unwrap();
    let e = ex.journal().get(&intent_key(&buy, "swap")).unwrap();
    let fill = e.fill.as_ref().unwrap();
    assert_eq!(fill["token_out"], "7770000000000000");
    assert_eq!(fill["gas_wei"], (0x30d40u128 * 1_000_000_000).to_string());
    assert_eq!(
        e.plan.as_ref().unwrap()["spend"],
        SPEND.to_string(),
        "expected side kept beside the actual"
    );

    // a sell of 5e15 tokens that pays 123 wei of BNB; sells continue with the kill switch set
    bed.chain.with(|s| {
        s.token_balance = SELL;
        s.allowance = SELL;
    });
    let sell = bed.intent(Side::Sell, SELL, 2);
    submit(&mut ex, &sell).await.unwrap();
    let hash = hex_hash(&bed.chain.sends()[1]);
    bed.chain.mine(
        &hash,
        true,
        vec![transfer_log(&token, &me, &other, SELL), withdrawal_log(123)],
    );
    ex.reconcile().await.unwrap();
    let fill = ex
        .journal()
        .get(&intent_key(&sell, "swap"))
        .unwrap()
        .fill
        .clone()
        .unwrap();
    assert_eq!(
        (fill["token_in"].as_str(), fill["bnb_out"].as_str()),
        (Some("5000000000000000"), Some("123"))
    );

    let book = positions(ex.journal());
    assert_eq!(
        book.get(&token.to_lower_hex()),
        Some(&2_770_000_000_000_000)
    );
    bed.chain.with(|s| s.token_balance = 2_770_000_000_000_000);
    assert!(
        balance_drift(&bed.chain, &me, &book)
            .await
            .unwrap()
            .is_empty()
    );
    bed.chain.with(|s| s.token_balance = 3_000_000_000_000_000);
    let drift = balance_drift(&bed.chain, &me, &book).await.unwrap();
    assert_eq!(
        (drift[0].journal, drift[0].chain),
        (2_770_000_000_000_000, 3_000_000_000_000_000)
    );
}

#[tokio::test]
async fn an_unreadable_chain_stops_reconciliation_and_changes_nothing() {
    let bed = Bed::new();
    let intent = bed.intent(Side::Buy, SPEND, 1);
    let mut ex = bed.executor().await;
    submit(&mut ex, &intent).await.unwrap();
    bed.chain.with(|s| s.down = true);

    assert!(ex.reconcile().await.is_err());

    assert_eq!(
        ex.journal()
            .get(&intent_key(&intent, "swap"))
            .unwrap()
            .state,
        State::Submitted
    );
}
