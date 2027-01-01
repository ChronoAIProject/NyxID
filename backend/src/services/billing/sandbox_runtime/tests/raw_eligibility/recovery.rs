use super::super::{raw_custody::call_raw, raw_delivery_classification::delivery_row, standing};
use super::*;
use crate::{
    models::billing_usage_delivery::{
        BillingUsageDelivery, COLLECTION_NAME as DELIVERIES, DeliveryState,
    },
    services::billing::{
        DiagnosticSeverity, recovery_indexes, reservation, sandbox_usage::delivery, webhook,
    },
};
use crate::{
    models::coordination::{CoordinationHolder, LEASE_COLLECTION_NAME},
    services::{
        billing::{
            reconcile::{RECONCILE_LEASE, ReconcileStats},
            reconcile_status::Pass,
        },
        coordination_service::LeaseStore,
    },
};

const METRIC: &str = "billable_metric_not_found";

mod reversals;

async fn priced(cpu: &str) -> Fixture {
    let db = crate::test_utils::connect_transaction_test_database("raw_delivery_recovery").await;
    let f = fixture_with_rates(db, |metric| {
        if metric == METRICS[0] {
            cpu
        } else {
            "0.00390625"
        }
        .parse()
        .unwrap()
    })
    .await;
    f.provider.balance_readback.store(true, Ordering::SeqCst);
    f
}

async fn charged() -> Fixture {
    let f = priced("0.001").await;
    let (_, billing, _, _, _) = ready_fact(&f).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(wallet(&f).await.pending_lago_debits, Credits::from_whole(2));
    Fixture { billing, ..f }
}

fn reject(f: &Fixture, code: &str) {
    f.provider
        .responses
        .lock()
        .unwrap()
        .push_back(LagoError::dead_letter(code, "provider fixture"));
}

async fn age(f: &Fixture, seconds: i64) {
    f.db.collection::<Document>(USAGE).update_many(doc! {"lago_acked":false},
        doc! {"$set":{"updated_at":bson::DateTime::from_chrono(Utc::now()-Duration::seconds(seconds))}})
        .await.unwrap();
    if seconds >= 300 {
        f.db.collection::<Document>(LEASE_COLLECTION_NAME)
            .update_one(
                doc! {"_id":RECONCILE_LEASE},
                doc! {"$set":{"checkpoint.raw_retry_after":bson::DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
    }
}

async fn push(f: &Fixture) -> u64 {
    f.billing
        .reconciler()
        .push_usage_for_test()
        .await
        .unwrap()
        .pushed
}

// Use a new holder every pass so a process-local throttle cannot pass this test.
async fn retry_with(f: &Fixture, billing: &BillingService) -> AppResult<u64> {
    let holder = CoordinationHolder {
        instance_id: Uuid::new_v4().to_string(),
        generation_id: Uuid::new_v4().to_string(),
    };
    let (token, checkpoint) = LeaseStore::acquire_with_checkpoint(
        &f.db,
        RECONCILE_LEASE,
        &holder,
        std::time::Duration::from_secs(120),
    )
    .await?
    .unwrap();
    let mut pass = Pass::new(checkpoint);
    let mut stats = ReconcileStats::default();
    billing
        .reconciler()
        .retry_refused(f.provider.as_ref(), &mut stats, &mut pass, &token)
        .await;
    assert!(pass.release(&f.db, &token).await?);
    pass.result(Ok(stats.pushed))
}

async fn replay(f: &Fixture) -> u64 {
    retry_with(f, &f.billing).await.unwrap()
}

async fn alarm(f: &Fixture, kind: &str) {
    let items = delivery::diagnostics(&f.db).await.unwrap();
    if kind.is_empty() {
        assert!(items.is_empty(), "{items:?}");
    } else {
        assert!(
            items
                .iter()
                .any(|i| i.code == format!("sandbox_delivery_{kind}")
                    && i.severity == DiagnosticSeverity::Action),
            "{items:?}"
        );
    }
}

async fn refresh(f: &Fixture, settled: i64) -> bool {
    *f.provider.pair.lock().unwrap() = Some(WalletPair {
        wallet_id: "test-wallet".into(),
        settled: Credits::from_whole(settled),
        consumed: Credits::ZERO,
    });
    let w = wallet(f).await;
    let reading = webhook::provider_snapshot(f.provider.as_ref(), &w)
        .await
        .unwrap();
    webhook::refresh_wallet_balance(&f.db, &w, reading)
        .await
        .unwrap()
        .is_some()
}

#[tokio::test]
async fn topup_releases_standing_and_ordinary_credit_with_refused_usage() {
    for (code, kind) in [(METRIC, "retry"), ("closed_period", "closed")] {
        let f = priced("0.001").await;
        standing::enable(&f).await;
        let (_, billing, _, _, _) = ready_fact(&f).await;
        let (f, router, token) = standing::configure(Fixture { billing, ..f }).await;
        let path = format!("/standing/{}", f.owner);
        let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
        assert_eq!(read().await.1["reason_code"], "ok");
        assert!(refresh(&f, 0).await);
        assert!(f.billing.apply_sandbox_usage().await.unwrap());
        assert_eq!(read().await.1["reason_code"], "credits_exhausted");
        let before = wallet(&f).await;
        reject(&f, code);
        reject(&f, code);
        age(&f, 45).await;
        assert_eq!(push(&f).await, 0);
        assert_eq!(
            wallet(&f).await.snapshot_generation,
            before.snapshot_generation + 4
        );
        assert!(
            webhook::refresh_wallet_balance(&f.db, &before, Credits::from_whole(99))
                .await
                .unwrap()
                .is_none()
        );
        alarm(&f, kind).await;
        let rows = f.db.collection::<Document>(USAGE);
        let at_rest = doc! {"status":"finalized","released":true,"lago_acked":false,
        "raw_refusal":code,"finalized_at":bson::DateTime::from_millis(1000)};
        assert_eq!(rows.count_documents(at_rest).await.unwrap(), 2);
        let receipts = f.db.collection::<Document>(DELIVERIES);
        let unresolved =
            doc! {"state":"rejected","expires_at":null,"resolved_at":null,"rejection_count":1_i64};
        assert_eq!(receipts.count_documents(unresolved).await.unwrap(), 2);
        // A third raw row still in transit bars publication.
        let mut other = delivery_row(&before, METRICS[2]);
        other.insert("raw_attempt", "active");
        other.insert(
            "funding",
            doc! {"wallet_charge_credits":Credits::from_whole(1)},
        );
        rows.insert_one(&other).await.unwrap();
        assert!(!refresh(&f, 10).await);
        rows.delete_one(doc! {"_id":other.get_str("_id").unwrap()})
            .await
            .unwrap();
        assert!(refresh(&f, 1).await);
        assert_eq!(read().await.1["reason_code"], "credits_exhausted");
        assert!(refresh(&f, 10).await);
        assert_eq!(read().await.1["reason_code"], "ok");
        let w = wallet(&f).await;
        assert_eq!(w.pending_lago_debits, Credits::from_whole(2));
        assert_eq!(w.available_credits().unwrap(), Credits::from_whole(8));
        assert!(
            reservation::try_reserve_prepaid(&f.db, &f.owner, Credits::from_whole(9))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            reservation::try_reserve_prepaid(&f.db, &f.owner, Credits::from_whole(8))
                .await
                .unwrap()
                .is_some()
        );
        reservation::release_wallet_hold(&f.db, &f.owner, Credits::from_whole(8))
            .await
            .unwrap();
        // A partial refresh keeps both positive charges and the ordinary debit.
        ordinary(&f).await;
        assert!(refresh(&f, 11).await);
        let partial = wallet(&f).await;
        assert_eq!(partial.pending_lago_debits, Credits::from_whole(3));
        assert_eq!(partial.available_credits().unwrap(), Credits::from_whole(8));
        assert_eq!(push(&f).await, 1);
        assert!(refresh(&f, 11).await);
        assert_eq!(wallet(&f).await.pending_lago_debits, Credits::from_whole(2));
        age(&f, if code == "closed_period" { 600 } else { 60 }).await;
        assert_eq!(replay(&f).await, 0);
        assert_eq!(push(&f).await, 0);
        assert_eq!(
            rows.count_documents(recovery_indexes::raw_push_filter(bson::DateTime::now()))
                .await
                .unwrap(),
            0
        );
        assert_eq!(f.provider.attempts.load(Ordering::SeqCst), 3);
        alarm(&f, kind).await;
        f.db.drop().await.unwrap();
    }
}

fn pause_acceptance(
    f: &Fixture,
) -> (
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
) {
    let (observed, accepted) = tokio::sync::oneshot::channel();
    let (resume, wait) = tokio::sync::oneshot::channel();
    *f.provider.pause.lock().unwrap() = Some(Acceptance {
        observed,
        resume: wait,
    });
    (accepted, resume)
}

#[tokio::test]
async fn superseded_attempt_leaves_the_current_receipt_and_generation_intact() {
    let f = charged().await;
    reject(&f, METRIC);
    age(&f, 45).await;
    assert_eq!(push(&f).await, 1);
    age(&f, 305).await;
    let (accepted, resume) = pause_acceptance(&f);
    let successor = async {
        tokio::time::timeout(std::time::Duration::from_secs(30), accepted)
            .await
            .unwrap()
            .unwrap();
        // A successor sees an unanswered send after the previous lease ends.
        age(&f, 45).await;
        reject(&f, METRIC);
        assert_eq!(push(&f).await, 0);
        let generation = wallet(&f).await.snapshot_generation;
        resume.send(()).unwrap();
        generation
    };
    let (_, generation) = tokio::join!(replay(&f), successor);
    assert_eq!(wallet(&f).await.snapshot_generation, generation);
    alarm(&f, "uncertain").await;
    assert!(!refresh(&f, 11).await);
    age(&f, 305).await;
    assert_eq!(replay(&f).await, 1);
    assert!(refresh(&f, 11).await);
    assert_eq!(
        wallet(&f).await.available_credits().unwrap(),
        Credits::from_whole(9)
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn late_acceptance_orders_two_clients_and_replaces_the_refresh_token() {
    let f = charged().await;
    let other = mongodb::Client::with_uri_str(crate::test_utils::selected_test_database_uri())
        .await
        .unwrap()
        .database(f.db.name());
    reject(&f, METRIC);
    age(&f, 45).await;
    assert_eq!(push(&f).await, 1);
    let original = f.provider.sent.lock().unwrap()[0].clone();
    // The sibling already cost 1. The remaining delivery costs another 1.
    assert!(refresh(&f, 11).await);
    let before = wallet(&f).await;
    assert_eq!(before.balance_credits, Credits::from_whole(10));
    assert_eq!(before.available_credits().unwrap(), Credits::from_whole(9));
    let first_read = webhook::provider_snapshot(f.provider.as_ref(), &before)
        .await
        .unwrap();
    let (accepted, resume) = pause_acceptance(&f);
    age(&f, 305).await;
    let b = async {
        tokio::time::timeout(std::time::Duration::from_secs(30), accepted)
            .await
            .unwrap()
            .unwrap();
        let during = other
            .collection::<BillingWallet>(WALLETS)
            .find_one(doc! {"_id":&before.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(during.snapshot_generation, before.snapshot_generation + 1);
        let reading = webhook::provider_snapshot(f.provider.as_ref(), &during)
            .await
            .unwrap();
        assert_eq!(reading.balance, Credits::from_whole(9));
        assert!(
            webhook::refresh_wallet_balance(&other, &before, first_read.clone())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            webhook::refresh_wallet_balance(&other, &during, reading.clone())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            wallet(&f).await.available_credits().unwrap(),
            Credits::from_whole(9)
        );
        alarm(&f, "retry").await;
        let request = other
            .collection::<Document>("billing_wallet_refresh_requests")
            .find_one(doc! {"_id":&before.id})
            .await
            .unwrap()
            .unwrap();
        resume.send(()).unwrap();
        (during, reading, request)
    };
    let (count, (during, reading, request)) = tokio::join!(replay(&f), b);
    assert_eq!(count, 1);
    assert_eq!(f.provider.sent.lock().unwrap()[2], original);
    assert_eq!(
        wallet(&f).await.snapshot_generation,
        during.snapshot_generation + 1
    );
    assert_eq!(
        other
            .collection::<Document>("billing_wallet_refresh_requests")
            .count_documents(
                doc! {"_id":&before.id,"token":{"$ne":request.get_str("token").unwrap()}}
            )
            .await
            .unwrap(),
        1
    );
    assert!(
        webhook::refresh_wallet_balance(&other, &during, reading)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        webhook::refresh_wallet_balance(&other, &before, first_read)
            .await
            .unwrap()
            .is_none()
    );
    webhook::service_refresh_requests(&other, f.provider.as_ref())
        .await
        .unwrap();
    let after = wallet(&f).await;
    assert_eq!(after.pending_lago_debits, Credits::ZERO);
    assert_eq!(after.available_credits().unwrap(), Credits::from_whole(9));
    alarm(&f, "").await;
    assert_eq!(push(&f).await, 0);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn acknowledged_delivery_follows_current_usage_when_lago_catches_up() {
    let f = charged().await;
    reject(&f, METRIC);
    age(&f, 45).await;
    assert_eq!(push(&f).await, 1);
    assert!(refresh(&f, 11).await);
    age(&f, 305).await;
    assert_eq!(replay(&f).await, 1);
    *f.provider.accrued.lock().unwrap() = Some(Credits::from_whole(1));
    assert!(refresh(&f, 11).await);
    assert_eq!(
        wallet(&f).await.available_credits().unwrap(),
        Credits::from_whole(10)
    );
    *f.provider.accrued.lock().unwrap() = None;
    assert!(refresh(&f, 11).await);
    assert_eq!(
        wallet(&f).await.available_credits().unwrap(),
        Credits::from_whole(9)
    );
    f.db.drop().await.unwrap();
}

async fn refund() -> Fixture {
    let f = priced("0.004").await;
    let (producer, billing, mut event, bytes, statement) = ready_fact(&f).await;
    let f = Fixture { billing, ..f };
    assert!(f.billing.apply_sandbox_usage().await.unwrap());
    age(&f, 45).await;
    assert_eq!(push(&f).await, 2);
    assert!(refresh(&f, 10).await);
    assert_eq!(wallet(&f).await.balance_credits, Credits::from_whole(5));
    revise_event(&mut event, &bytes, 2, 500, 256);
    let correction = serde_json::to_vec(&event).unwrap();
    accept_event(&f, &producer, &correction).await;
    accept_statement(
        &f,
        &producer,
        &corrected_statement(&event, &correction, &statement, 2),
    )
    .await;
    assert!(f.billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(
        wallet(&f).await.pending_lago_debits,
        Credits::from_whole(-2)
    );
    age(&f, 45).await;
    f
}

async fn ordinary(f: &Fixture) -> String {
    let row = delivery_row(&wallet(f).await, BillingMetric::Requests);
    f.provider.rates.lock().unwrap().push(PlanRate {
        lago_metric_code: row.get_str("lago_metric_code").unwrap().into(),
        credits_per_unit_pico: Some(1_000_000_000_000),
        credits_per_unit_micros: 1_000_000,
    });
    let id = row.get_str("_id").unwrap().to_owned();
    f.db.collection::<Document>(USAGE)
        .insert_one(row)
        .await
        .unwrap();
    f.db.collection::<Document>(WALLETS)
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$inc":{"pending_lago_debits":Credits::from_whole(1)}},
        )
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn signed_refusal_survives_partial_and_full_refresh_and_credits_once() {
    let f = refund().await;
    reject(&f, METRIC);
    assert_eq!(push(&f).await, 0);
    ordinary(&f).await;
    assert!(refresh(&f, 20).await);
    assert_eq!(
        wallet(&f).await.available_credits().unwrap(),
        Credits::from_whole(16)
    );
    assert_eq!(
        wallet(&f).await.pending_lago_debits,
        Credits::from_whole(-1)
    );
    // Account for the ordinary row in the provider total.
    assert_eq!(push(&f).await, 1);
    assert!(refresh(&f, 20).await);
    let w = wallet(&f).await;
    assert_eq!(w.pending_lago_debits, Credits::from_whole(-2));
    assert_eq!(w.available_credits().unwrap(), Credits::from_whole(16));
    age(&f, 305).await;
    assert_eq!(replay(&f).await, 1);
    assert!(refresh(&f, 20).await);
    assert_eq!(
        wallet(&f).await.available_credits().unwrap(),
        Credits::from_whole(16)
    );
    let sent = f.provider.sent.lock().unwrap().clone();
    assert_eq!(sent[2], sent[4]);
    assert_eq!(sent[2].properties.quantity, json!(-500));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn unrelated_duplicate_on_first_send_keeps_the_debt_and_alarms() {
    let f = charged().await;
    for _ in 0..2 {
        let mut error = LagoError::duplicate("external_id already exists");
        error.code = Some("validation_errors".into());
        f.provider.responses.lock().unwrap().push_back(error);
    }
    age(&f, 45).await;
    assert_eq!(push(&f).await, 0);
    let uncertain = doc! {"raw_refusal":"duplicate_unconfirmed","raw_uncertain":true,
    "raw_attempt":{"$exists":false},"lago_acked":false};
    assert_eq!(
        f.db.collection::<Document>(USAGE)
            .count_documents(uncertain)
            .await
            .unwrap(),
        2
    );
    alarm(&f, "uncertain").await;
    assert!(!refresh(&f, 10).await);
    assert_eq!(wallet(&f).await.pending_lago_debits, Credits::from_whole(2));
    age(&f, 305).await;
    assert_eq!(replay(&f).await, 2);
    assert!(refresh(&f, 10).await);
    assert_eq!(
        wallet(&f).await.available_credits().unwrap(),
        Credits::from_whole(8)
    );
    alarm(&f, "").await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn uncertain_refund_waits_for_transaction_proof_across_partial_and_full_reads() {
    let f = refund().await;
    f.provider.lost_ack.store(true, Ordering::SeqCst);
    assert_eq!(
        f.billing
            .reconciler()
            .push_usage_outage_for_test()
            .await
            .retried,
        1
    );
    age(&f, 45).await;
    reject(&f, METRIC);
    assert_eq!(push(&f).await, 0);
    alarm(&f, "uncertain").await;
    ordinary(&f).await;
    assert!(!refresh(&f, 20).await);
    assert_eq!(
        wallet(&f).await.available_credits().unwrap(),
        Credits::from_whole(6)
    );
    assert_eq!(push(&f).await, 1);
    assert!(!refresh(&f, 20).await);
    let mut unrelated = LagoError::duplicate("other field");
    unrelated.code = Some("validation_errors".into());
    f.provider.responses.lock().unwrap().push_back(unrelated);
    age(&f, 305).await;
    assert_eq!(replay(&f).await, 0);
    alarm(&f, "uncertain").await;
    age(&f, 305).await;
    assert_eq!(replay(&f).await, 1);
    assert!(refresh(&f, 20).await);
    assert_eq!(
        wallet(&f).await.available_credits().unwrap(),
        Credits::from_whole(16)
    );
    let receipt =
        f.db.collection::<BillingUsageDelivery>(DELIVERIES)
            .find_one(doc! {"rejection_count":2_i64})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(receipt.state, DeliveryState::Acknowledged);
    assert!(receipt.duplicate_acknowledgement && receipt.expires_at.is_some());
    assert_eq!(f.provider.events.lock().unwrap().len(), 4);
    alarm(&f, "").await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn unanswered_retry_keeps_the_ordinary_schedule_and_the_wallet_fence() {
    let f = charged().await;
    age(&f, 45).await;
    reject(&f, METRIC);
    assert_eq!(push(&f).await, 1);
    age(&f, 305).await;
    for ingest in [false, true] {
        let mut cfg = (*f.billing.config).clone();
        cfg.sandbox_usage.ingest = ingest;
        cfg.sandbox_usage.debit = !ingest;
        let off = BillingService::new_with_lago(f.db.clone(), Arc::new(cfg), f.provider.clone());
        assert_eq!(
            off.reconciler().push_usage_for_test().await.unwrap().pushed,
            0
        );
        assert_eq!(retry_with(&f, &off).await.unwrap(), 0);
    }
    f.provider.lost_ack.store(true, Ordering::SeqCst);
    assert!(retry_with(&f, &f.billing).await.is_err());
    assert!(!refresh(&f, 11).await);
    alarm(&f, "retry").await;
    age(&f, 45).await;
    assert_eq!(push(&f).await, 1);
    assert!(refresh(&f, 11).await);
    assert_eq!(
        wallet(&f).await.available_credits().unwrap(),
        Credits::from_whole(9)
    );
    alarm(&f, "").await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn ordinary_refusal_keeps_its_receipt_deadline_and_wallet_rules() {
    let f = fixture("ordinary_delivery").await;
    let id = ordinary(&f).await;
    reject(&f, METRIC);
    assert_eq!(
        f.billing
            .reconciler()
            .push_usage_for_test()
            .await
            .unwrap()
            .dead_lettered,
        1
    );
    let row =
        f.db.collection::<Document>(USAGE)
            .find_one(doc! {"_id":&id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.get_str("status"), Ok("dead_letter"));
    assert!(!row.contains_key("raw_refusal") && !row.contains_key("raw_attempt"));
    let receipt =
        f.db.collection::<BillingUsageDelivery>(DELIVERIES)
            .find_one(doc! {"transaction_id":id})
            .await
            .unwrap()
            .unwrap();
    assert!(receipt.expires_at.is_some());
    let balance = Credits::from_whole(9);
    let before = wallet(&f).await;
    let applied = webhook::refresh_wallet_balance(&f.db, &before, balance)
        .await
        .unwrap()
        .unwrap();
    assert!(applied.pending_debits_cleared);
    let after = wallet(&f).await;
    assert_eq!(after.balance_credits, balance);
    assert_eq!(after.pending_lago_debits, Credits::ZERO);
    assert_eq!(after.snapshot_generation, before.snapshot_generation + 1);
    alarm(&f, "").await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn first_send_and_booking_each_invalidate_an_earlier_provider_read() {
    let f = priced("0.001").await;
    let (_, billing, _, _, _) = ready_fact(&f).await;
    let f = Fixture { billing, ..f };
    let other = mongodb::Client::with_uri_str(crate::test_utils::selected_test_database_uri())
        .await
        .unwrap()
        .database(f.db.name());
    let before = wallet(&f).await;
    let reading = webhook::provider_snapshot(f.provider.as_ref(), &before)
        .await
        .unwrap();
    assert!(f.billing.apply_sandbox_usage().await.unwrap());
    assert!(
        webhook::refresh_wallet_balance(&other, &before, reading)
            .await
            .unwrap()
            .is_none()
    );
    assert!(refresh(&f, 10).await);
    let booked = wallet(&f).await;
    assert_eq!(booked.pending_lago_debits, Credits::from_whole(2));
    let reading = webhook::provider_snapshot(f.provider.as_ref(), &booked)
        .await
        .unwrap();
    age(&f, 45).await;
    let (accepted, resume) = pause_acceptance(&f);
    let publish = async {
        tokio::time::timeout(std::time::Duration::from_secs(30), accepted)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            wallet(&f).await.snapshot_generation,
            booked.snapshot_generation + 1
        );
        assert!(
            webhook::refresh_wallet_balance(&other, &booked, reading.clone())
                .await
                .unwrap()
                .is_none()
        );
        assert!(!refresh(&f, 10).await);
        resume.send(()).unwrap();
    };
    let (count, ()) = tokio::join!(push(&f), publish);
    assert_eq!(count, 2);
    assert!(
        webhook::refresh_wallet_balance(&other, &booked, reading)
            .await
            .unwrap()
            .is_none()
    );
    assert!(refresh(&f, 10).await);
    assert_eq!(
        wallet(&f).await.available_credits().unwrap(),
        Credits::from_whole(8)
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn unsent_delivery_uses_creation_time_even_before_the_first_attempt() {
    let f = charged().await;
    let rows = f.db.collection::<Document>(USAGE);
    let untouched = doc! {"lago_acked":false,"attempt":0};
    let created = |minutes| bson::DateTime::from_chrono(Utc::now() - Duration::minutes(minutes));
    for (minutes, expected) in [(14, ""), (16, "unsent")] {
        let changed = rows
            .update_many(
                untouched.clone(),
                doc! {"$set":{"created_at":created(minutes)}},
            )
            .await
            .unwrap();
        assert_eq!(changed.matched_count, 2);
        alarm(&f, expected).await;
    }
    age(&f, 45).await;
    assert_eq!(push(&f).await, 2);
    alarm(&f, "").await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn missing_provider_metric_before_dispatch_allows_topup_and_alerts_by_creation_time() {
    let f = priced("0.001").await;
    standing::enable(&f).await;
    let (_, billing, _, _, _) = ready_fact(&f).await;
    let (f, router, token) = standing::configure(Fixture { billing, ..f }).await;
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    assert_eq!(read().await.1["reason_code"], "ok");
    assert!(refresh(&f, 0).await);
    assert!(f.billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(read().await.1["reason_code"], "credits_exhausted");
    f.provider.rates.lock().unwrap().remove(0);
    age(&f, 45).await;
    assert!(f.billing.reconciler().push_usage_for_test().await.is_err());
    assert_eq!(f.provider.attempts.load(Ordering::SeqCst), 0);
    alarm(&f, "").await;
    let old = bson::DateTime::from_chrono(Utc::now() - Duration::minutes(16));
    let rows = f.db.collection::<Document>(USAGE);
    let result = rows
        .update_many(
            doc! {"attempt":{"$gt":0},"raw_attempt":{"$exists":false}},
            doc! {"$set":{"created_at":old,"updated_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    assert_eq!(result.matched_count, 2);
    alarm(&f, "unsent").await;
    assert!(refresh(&f, 10).await);
    assert_eq!(read().await.1["reason_code"], "ok");
    assert_eq!(
        wallet(&f).await.available_credits().unwrap(),
        Credits::from_whole(8)
    );
    assert!(
        reservation::try_reserve_prepaid(&f.db, &f.owner, Credits::from_whole(8))
            .await
            .unwrap()
            .is_some()
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn replacement_provider_wallet_cannot_release_the_original_wallet() {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path, query_param},
    };
    let f = priced("0.001").await;
    standing::enable(&f).await;
    let (_, billing, _, _, _) = ready_fact(&f).await;
    let (f, router, token) = standing::configure(Fixture { billing, ..f }).await;
    let route = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &route, vec![]);
    assert_eq!(read().await.1["reason_code"], "ok");

    let server = MockServer::start().await;
    Mock::given(method("GET")).and(path("/api/v1/wallets"))
        .and(query_param("external_customer_id", f.owner.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"wallets":[
            {"status":"terminated","external_customer_id":f.owner,"lago_id":"test-wallet","credits_balance":"0"},
            {"status":"active","external_customer_id":f.owner,"lago_id":"replacement","credits_balance":"20",
             "consumed_credits":"0","currency":"USD","rate_amount":"1"}
        ]}))).mount(&server).await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/customers/{}/current_usage", f.owner)))
        .and(query_param("external_subscription_id", "test-subscription"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"customer_usage":{"total_amount_cents":0}})),
        )
        .expect(2)
        .mount(&server)
        .await;
    let lago = LagoClient::new(server.uri(), "test-key".into()).unwrap();
    let ordinary = wallet(&f).await;
    let reading = webhook::provider_snapshot(&lago, &ordinary).await.unwrap();
    assert!(reading.binding_mismatch && reading.pair.is_none());
    assert_eq!(reading.balance, Credits::from_whole(20));
    assert!(
        webhook::refresh_wallet_balance(&f.db, &ordinary, reading)
            .await
            .unwrap()
            .is_some()
    );

    assert!(refresh(&f, 0).await);
    assert!(f.billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(read().await.1["reason_code"], "credits_exhausted");
    let pinned = wallet(&f).await;
    assert_eq!(pinned.pending_lago_debits, Credits::from_whole(2));
    assert!(
        lago.verify_sandbox_wallet(&f.owner, "test-wallet")
            .await
            .is_err()
    );
    let reading = webhook::provider_snapshot(&lago, &pinned).await.unwrap();
    assert_eq!(reading.balance, Credits::from_whole(20));
    assert!(
        webhook::refresh_wallet_balance(&f.db, &pinned, reading)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(wallet(&f).await, pinned);
    assert_eq!(read().await.1["reason_code"], "credits_exhausted");
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn definite_client_errors_end_dispatch_but_request_timeout_keeps_it_open() {
    for status in [401, 403, 429, 408] {
        let f = charged().await;
        let mut error = LagoError::retry("retry under ordinary policy");
        error.status = Some(reqwest::StatusCode::from_u16(status).unwrap());
        if status == 408 {
            error.kind = LagoErrorKind::DeadLetter;
        }
        f.provider.responses.lock().unwrap().push_back(error);
        age(&f, 45).await;
        let rows = f.db.collection::<Document>(USAGE);
        if status == 408 {
            assert_eq!(
                f.billing
                    .reconciler()
                    .push_usage_outage_for_test()
                    .await
                    .retried,
                1
            );
            assert_eq!(
                rows.count_documents(doc! {"raw_attempt":{"$type":"string"},"status":"finalized"})
                    .await
                    .unwrap(),
                1
            );
            assert!(!refresh(&f, 11).await);
            age(&f, 45).await;
            assert_eq!(push(&f).await, 1);
        } else {
            assert_eq!(push(&f).await, 1);
            assert_eq!(rows.count_documents(doc! {"raw_refusal":"provider_refused","raw_attempt":{"$exists":false},"raw_uncertain":false}).await.unwrap(),1);
            alarm(&f, "retry").await;
        }
        assert!(refresh(&f, 11).await);
        assert_eq!(
            wallet(&f).await.available_credits().unwrap(),
            Credits::from_whole(9)
        );
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn eleven_refusals_share_one_ten_row_minute_across_lease_holders() {
    let f = priced("0.001").await;
    let (producer, billing, mut event, mut bytes, mut statement) = ready_fact(&f).await;
    let f = Fixture { billing, ..f };
    assert!(f.billing.apply_sandbox_usage().await.unwrap());
    // Two initial rows, then nine signed corrections to just the CPU metric.
    for revision in 2..=10 {
        revise_event(&mut event, &bytes, revision, 1000 - 10 * revision, 256);
        bytes = serde_json::to_vec(&event).unwrap();
        accept_event(&f, &producer, &bytes).await;
        statement = accept_statement(
            &f,
            &producer,
            &corrected_statement(&event, &bytes, &statement, revision),
        )
        .await;
        assert!(f.billing.apply_sandbox_usage().await.unwrap());
    }
    for _ in 0..11 {
        reject(&f, METRIC);
    }
    age(&f, 45).await;
    assert_eq!(push(&f).await, 0);
    let original = f.provider.sent.lock().unwrap().clone();
    assert_eq!(original.len(), 11);
    let rows = f.db.collection::<Document>(USAGE);
    for (index, event) in original.iter().enumerate() {
        rows.update_one(
            doc! {"_id":&event.transaction_id},
            doc! {"$set":{"updated_at":bson::DateTime::from_millis(index as i64)}},
        )
        .await
        .unwrap();
    }
    assert_eq!(push(&f).await, 0);
    assert_eq!(
        rows.count_documents(recovery_indexes::raw_push_filter(bson::DateTime::now()))
            .await
            .unwrap(),
        0
    );
    assert_eq!(replay(&f).await, 10);
    assert_eq!(replay(&f).await, 0);
    assert_eq!(&f.provider.sent.lock().unwrap()[11..], &original[..10]);
    assert!(refresh(&f, 10).await);
    assert_eq!(
        wallet(&f).await.available_credits().unwrap(),
        "8.1".parse::<Credits>().unwrap()
    );
    age(&f, 305).await;
    assert_eq!(replay(&f).await, 1);
    assert_eq!(&f.provider.sent.lock().unwrap()[11..], &original[..]);
    assert!(refresh(&f, 10).await);
    assert_eq!(
        wallet(&f).await.available_credits().unwrap(),
        "8.1".parse::<Credits>().unwrap()
    );
    alarm(&f, "").await;
    f.db.drop().await.unwrap();
}
