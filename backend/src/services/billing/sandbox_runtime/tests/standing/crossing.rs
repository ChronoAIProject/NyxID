use super::super::{raw_delivery_classification::delivery_row, raw_eligibility::ready_fact};
use super::*;
use crate::services::billing::webhook;
use standing::RestrictionHistory;

fn provider(f: &Fixture, settled: i64, consumed: i64) -> WalletPair {
    let pair = WalletPair {
        wallet_id: "test-wallet".into(),
        settled: Credits::from_whole(settled),
        consumed: Credits::from_whole(consumed),
    };
    *f.provider.pair.lock().unwrap() = Some(pair.clone());
    f.provider.balance_readback.store(true, Ordering::SeqCst);
    pair
}

pub(super) async fn baseline(f: &Fixture, settled: i64) {
    let w = wallet(f).await;
    let pair = provider(f, settled, 0);
    change(
        f,
        doc! {"cma_wallet_pair":{
            "synced_ms":w.balance_synced_at.timestamp_millis(),"balance":w.balance_credits,
            "pair":bson::to_document(&pair).unwrap()
        }},
    )
    .await;
}

async fn pending(f: &Fixture, at: i64) {
    change(
        f,
        doc! {"cma_crossing":{"at_ms":at,"token":Uuid::new_v4().to_string()},
        "pending_lago_debits":Credits::from_whole(10)},
    )
    .await;
}

async fn history(f: &Fixture) -> RestrictionHistory {
    RestrictionHistory::read(&f.db, None, &f.owner)
        .await
        .unwrap()
}

async fn status(router: &Router, token: &str, f: &Fixture) -> StatusCode {
    call_raw(
        router,
        Some(token),
        "GET",
        &format!("/standing/{}", f.owner),
        vec![],
    )
    .await
    .0
}

#[tokio::test]
async fn six_minute_snapshot_with_unsent_model_and_raw_usage_confirms_at_debit_time() {
    let f = fixture("crossing_stale").await;
    let (_, billing, _, _, _) = ready_fact(&f).await;
    enable(&f).await;
    select_payer(&f).await;
    let old = bson::DateTime::from_chrono(Utc::now() - Duration::minutes(6));
    let pending = Credits::from_whole(10)
        .checked_sub(Credits::from_pico(12_560_000).unwrap())
        .unwrap();
    change(
        &f,
        doc! {"balance_synced_at":old,"pending_lago_debits":pending},
    )
    .await;
    let model = delivery_row(&wallet(&f).await, BillingMetric::Requests);
    f.db.collection::<Document>(USAGE)
        .insert_one(model)
        .await
        .unwrap();
    baseline(&f, 10).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    let before = history(&f).await;
    assert!(before.periods.is_empty());
    let at = before.crossing.unwrap().at_ms;
    // An acknowledgement advances the generation without changing either
    // balance field. The valid comparison must survive both advances.
    f.db.collection::<Document>(WALLETS)
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$inc":{"snapshot_generation":1_i64}},
        )
        .await
        .unwrap();
    let (f, router, token) = configure(Fixture { billing, ..f }).await;
    f.billing.confirm_sandbox_crossing().await;
    assert_eq!(count(&f).await, 1);
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), 1);
    // A hint alone cannot pause. The receiver needs a new standing read
    // even though the balance refresh still cannot clear the raw rows.
    let (code, body) = call_raw(
        &router,
        Some(&token),
        "GET",
        &format!("/standing/{}", f.owner),
        vec![],
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["funding_state"], "restricted");
    let after = history(&f).await;
    assert!(after.crossing.is_none());
    assert_eq!(after.periods.len(), 1);
    assert_eq!(after.periods[0].start_ms, at);
    assert_eq!(wallet(&f).await.balance_synced_at, old.to_chrono());
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), 2);
    assert_eq!(f.provider.usage_reads.load(Ordering::SeqCst), 0);
    assert_eq!(count(&f).await, 1);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn outage_survives_restart_and_two_workers_publish_only_once() {
    let (f, router, token) = setup_debit("crossing_restart").await;
    select_payer(&f).await;
    let at = Utc::now();
    baseline(&f, 10).await;
    pending(&f, at.timestamp_millis()).await;
    let saved = history(&f).await.crossing.unwrap();
    f.provider.balance_readback.store(false, Ordering::SeqCst);
    let read = || status(&router, &token, &f);
    assert_eq!(
        standing::CLOCK.scope(at, read()).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    f.provider.balance_readback.store(true, Ordering::SeqCst);
    standing::CLOCK
        .scope(
            at + Duration::seconds(4),
            Worker::default().pass(&f.billing),
        )
        .await
        .unwrap();
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), 1);
    assert_eq!(count(&f).await, 0);
    let before = history(&f).await;
    assert!(before.periods.is_empty());
    assert_eq!(before.crossing.unwrap().token, saved.token);
    standing::CLOCK
        .scope(at + Duration::seconds(5), async {
            let mut a = Worker::default();
            let mut b = Worker::default();
            let (a, b) = tokio::join!(a.pass(&f.billing), b.pass(&f.billing));
            a.unwrap();
            b.unwrap();
        })
        .await;
    assert_eq!(count(&f).await, 1);
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), 2);
    let after = history(&f).await;
    assert!(after.crossing.is_none());
    assert_eq!(after.periods.len(), 1);
    assert_eq!(after.periods[0].start_ms, saved.at_ms);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn foreign_refresh_invalidates_either_half_of_the_binding() {
    for sync_only in [true, false] {
        let (f, router, token) = setup_debit("crossing_foreign").await;
        select_payer(&f).await;
        baseline(&f, 10).await;
        pending(&f, Utc::now().timestamp_millis()).await;
        let update = if sync_only {
            doc! {"balance_synced_at":bson::DateTime::from_chrono(Utc::now()-Duration::minutes(1))}
        } else {
            doc! {"balance_credits":Credits::from_whole(9)}
        };
        change(&f, update).await;
        assert_eq!(
            status(&router, &token, &f).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(history(&f).await.periods.is_empty());
        assert_eq!(count(&f).await, 0);
        assert_eq!(f.provider.reads.load(Ordering::SeqCst), 0);
        f.db.drop().await.unwrap();
    }
}

async fn refresh(f: &Fixture, accrued: i64) {
    *f.provider.accrued.lock().unwrap() = Some(Credits::from_whole(accrued));
    let w = wallet(f).await;
    let reading = webhook::provider_snapshot(f.provider.as_ref(), &w)
        .await
        .unwrap();
    assert!(
        webhook::refresh_wallet_balance(&f.db, &w, reading)
            .await
            .unwrap()
            .is_some()
    );
}

async fn has_pair(f: &Fixture) -> bool {
    f.db.collection::<Document>(WALLETS)
        .find_one(doc! {"owner_id":&f.owner,"cma_wallet_pair":{"$exists":true}})
        .await
        .unwrap()
        .is_some()
}

#[tokio::test]
async fn recent_wallet_with_unseen_topup_or_equal_invoice_never_publishes_a_stop() {
    for (settled, consumed, accrued) in [(20, 0, 10), (10, 10, 0)] {
        let (f, router, token) = setup_debit("crossing_topup").await;
        select_payer(&f).await;
        let read = || status(&router, &token, &f);
        assert_eq!(read().await, StatusCode::OK);
        let initial = count(&f).await;
        change(
            &f,
            doc! {"balance_synced_at":bson::DateTime::from_chrono(Utc::now()-Duration::minutes(2))},
        )
        .await;
        baseline(&f, 10).await;
        pending(&f, Utc::now().timestamp_millis()).await;
        provider(&f, settled, consumed);
        assert_eq!(read().await, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(read().await, StatusCode::SERVICE_UNAVAILABLE);
        assert!(history(&f).await.crossing.is_some());
        assert!(history(&f).await.periods.is_empty());
        assert_eq!(count(&f).await, initial);
        assert_eq!(f.provider.reads.load(Ordering::SeqCst), 1);
        *f.provider.accrued.lock().unwrap() = Some(Credits::from_whole(accrued));
        webhook::service_refresh_requests(&f.db, f.provider.as_ref())
            .await
            .unwrap();
        assert!(history(&f).await.crossing.is_none());
        assert_eq!(wallet(&f).await.balance_credits, Credits::from_whole(10));
        assert_eq!(read().await, StatusCode::OK);
        assert!(history(&f).await.periods.is_empty());
        assert_eq!(count(&f).await, initial);
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn partial_refresh_invalidates_pair_and_four_credits_survive_full_refresh() {
    let (f, router, token) = setup_debit("crossing_partial").await;
    select_payer(&f).await;
    assert_eq!(status(&router, &token, &f).await, StatusCode::OK);
    provider(&f, 10, 0);
    refresh(&f, 0).await;
    assert!(has_pair(&f).await);
    let w = wallet(&f).await;
    let rows = f.db.collection::<Document>(USAGE);
    let mut acked = delivery_row(&w, BillingMetric::Requests);
    acked.insert("lago_acked", true);
    rows.insert_many([acked, delivery_row(&w, BillingMetric::Requests)])
        .await
        .unwrap();
    // 4 seen by Lago and 1.99 unsent. All 5.99 remain in pending.
    change(
        &f,
        doc! {"pending_lago_debits":Credits::from_micros(5_990_000)},
    )
    .await;
    refresh(&f, 4).await;
    assert!(!has_pair(&f).await);
    let partial = wallet(&f).await;
    assert_eq!(partial.balance_credits, Credits::from_whole(6));
    assert_eq!(partial.pending_lago_debits, Credits::from_micros(5_990_000));
    // One more cent of raw usage would appear to spend the last credit.
    change(
        &f,
        doc! {"pending_lago_debits":Credits::from_whole(6),
        "cma_crossing":{"at_ms":Utc::now().timestamp_millis(),"token":Uuid::new_v4().to_string()}},
    )
    .await;
    let hints = count(&f).await;
    assert_eq!(
        status(&router, &token, &f).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(history(&f).await.periods.is_empty());
    assert_eq!(count(&f).await, hints);
    rows.update_many(doc! {}, doc! {"$set":{"lago_acked":true}})
        .await
        .unwrap();
    refresh(&f, 6).await;
    assert!(has_pair(&f).await);
    assert!(history(&f).await.crossing.is_none());
    assert_eq!(wallet(&f).await.balance_credits, Credits::from_whole(4));
    assert_eq!(wallet(&f).await.pending_lago_debits, Credits::ZERO);
    let (_, body) = call_raw(
        &router,
        Some(&token),
        "GET",
        &format!("/standing/{}", f.owner),
        vec![],
    )
    .await;
    assert_eq!(body["funding_state"], "normal");
    f.db.drop().await.unwrap();
}

async fn issue_gift(f: &Fixture, now: bson::DateTime) {
    f.db.collection::<Document>("credit_grants").insert_one(doc!{
        "_id":Uuid::new_v4().to_string(),"batch_id":"standing","recipient_user_id":&f.owner,"target_kind":"selected_users",
        "amount_credits":10_i64,"amount":Credits::from_whole(10),"remaining":Credits::from_whole(10),
        "scope":{"all_services":true},"status":"active","issued_ledgered_at":now,"reserved":Credits::ZERO,
        "granted_by":"admin","created_at":now,"updated_at":now,
    }).await.unwrap();
}

#[tokio::test]
async fn local_recovery_cancels_before_retry_even_when_the_answer_does_not_change() {
    for gift in [true, false] {
        let (f, router, token) = setup_debit("crossing_local").await;
        select_payer(&f).await;
        let read = || status(&router, &token, &f);
        assert_eq!(read().await, StatusCode::OK);
        let hints = count(&f).await;
        let at = Utc::now();
        let now = bson::DateTime::from_chrono(at);
        if gift {
            pending(&f, at.timestamp_millis()).await;
        } else {
            change(&f, doc! {"suspended":true}).await;
        }
        // No pair. Claim and back off before the local recovery.
        assert_eq!(
            standing::CLOCK.scope(at, read()).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(history(&f).await.crossing.is_some());
        if gift {
            issue_gift(&f, now).await;
            assert_eq!(standing::CLOCK.scope(at, read()).await, StatusCode::OK);
        } else {
            change(&f, doc! {"suspended":false}).await;
            standing::CLOCK
                .scope(at, Worker::default().pass(&f.billing))
                .await
                .unwrap();
        }
        let after = history(&f).await;
        assert!(after.crossing.is_none());
        assert!(after.periods.is_empty());
        assert_eq!(f.provider.reads.load(Ordering::SeqCst), 0);
        assert_eq!(count(&f).await, hints);
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn local_recovery_cancels_even_when_the_expired_answer_cannot_refresh() {
    let (f, router, token) = setup_debit("crossing_stale_recovery").await;
    select_payer(&f).await;
    let at = Utc::now();
    pending(&f, at.timestamp_millis()).await;
    change(
        &f,
        doc! {"pending_lago_debits":Credits::ZERO,
        "balance_synced_at":bson::DateTime::from_chrono(at-Duration::minutes(6))},
    )
    .await;
    assert_eq!(
        status(&router, &token, &f).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let after = history(&f).await;
    assert!(after.crossing.is_none());
    assert!(after.periods.is_empty());
    assert_eq!(count(&f).await, 0);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn partial_topup_restores_local_credit_during_delivery() {
    let (f, router, token) = setup_debit("crossing_partial_topup").await;
    select_payer(&f).await;
    baseline(&f, 10).await;
    pending(&f, Utc::now().timestamp_millis()).await;
    f.db.collection::<Document>(USAGE)
        .insert_one(delivery_row(&wallet(&f).await, BillingMetric::Requests))
        .await
        .unwrap();
    provider(&f, 20, 0);
    refresh(&f, 0).await;
    assert!(!has_pair(&f).await);
    assert_eq!(
        wallet(&f).await.pending_lago_debits,
        Credits::from_whole(10)
    );
    assert!(history(&f).await.crossing.is_none());
    assert_eq!(status(&router, &token, &f).await, StatusCode::OK);
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), 1);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn worker_rechecks_positive_snapshots_until_usage_catches_up_without_new_debits() {
    let (f, router, token) = setup_debit("crossing_lag").await;
    select_payer(&f).await;
    baseline(&f, 10).await;
    pending(&f, Utc::now().timestamp_millis()).await;
    refresh(&f, 0).await;
    assert!(history(&f).await.crossing.is_none());
    assert_eq!(status(&router, &token, &f).await, StatusCode::OK);
    let mut worker = Worker::default();
    let start = Utc::now();
    for (age, accrued) in [(60, 0), (120, 10)] {
        let at = start + Duration::seconds(age);
        // Simulate the age of the last real refresh on the worker clock.
        change(
            &f,
            doc! {"balance_synced_at":bson::DateTime::from_chrono(at-Duration::seconds(60)),
            "cma_wallet_pair.synced_ms":(at-Duration::seconds(60)).timestamp_millis()},
        )
        .await;
        *f.provider.accrued.lock().unwrap() = Some(Credits::from_whole(accrued));
        standing::CLOCK
            .scope(at, worker.pass(&f.billing))
            .await
            .unwrap();
        assert!(history(&f).await.periods.is_empty());
        webhook::service_refresh_requests(&f.db, f.provider.as_ref())
            .await
            .unwrap();
        assert_eq!(
            wallet(&f).await.balance_credits,
            Credits::from_whole(10 - accrued)
        );
    }
    assert_eq!(f.provider.usage_reads.load(Ordering::SeqCst), 3);
    let stop = start + Duration::seconds(125);
    standing::CLOCK
        .scope(stop, worker.pass(&f.billing))
        .await
        .unwrap();
    let after = history(&f).await;
    assert!(after.crossing.is_none());
    assert_eq!(after.periods.len(), 1);
    assert_eq!(after.periods[0].start_ms, stop.timestamp_millis());
    assert_eq!(count(&f).await, 2);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn unselected_owner_has_no_confirmation_read_or_new_wallet_fields() {
    let (f, router, token) = setup_debit("crossing_other").await;
    select_payer(&f).await;
    f.db.collection::<Document>(SETTINGS)
        .update_one(
            doc! {},
            doc! {"$set":{"fixture_payer":Uuid::new_v4().to_string()}},
        )
        .await
        .unwrap();
    change(&f, doc! {"balance_credits":Credits::ZERO}).await;
    provider(&f, 10, 0);
    assert_eq!(status(&router, &token, &f).await, StatusCode::OK);
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), 0);
    refresh(&f, 0).await;
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), 1);
    assert_eq!(f.provider.usage_reads.load(Ordering::SeqCst), 1);
    assert!(!has_pair(&f).await);
    assert!(history(&f).await.crossing.is_none());
    assert!(history(&f).await.periods.is_empty());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn continuing_wallet_hold_needs_no_further_provider_reads() {
    let (f, router, token) = setup_debit("crossing_hold_renewal").await;
    select_payer(&f).await;
    change(&f, doc! {"suspended":true}).await;
    baseline(&f, 10).await;
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    let (code, held) = read().await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(held["reason_code"], "wallet_on_hold");
    assert_eq!(held["standing_revision"], "1");
    assert_eq!(held["restricted_since_revision"], "1");
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), 1);

    f.provider.balance_readback.store(false, Ordering::SeqCst);
    let mut worker = Worker::default();
    let start = Utc::now();
    for seconds in [5, 10] {
        let at = start + Duration::seconds(seconds);
        standing::CLOCK
            .scope(at, worker.pass(&f.billing))
            .await
            .unwrap();
        let (code, body) = standing::CLOCK.scope(at, read()).await;
        assert_eq!(code, StatusCode::OK, "{body}");
        assert_eq!(body["reason_code"], "wallet_on_hold");
        assert_eq!(body["standing_revision"], "1");
        assert_eq!(body["restricted_since_revision"], "1");
    }
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), 1);
    assert_eq!(f.provider.usage_reads.load(Ordering::SeqCst), 0);
    assert_eq!(count(&f).await, 1);
    let after = history(&f).await;
    assert!(after.crossing.is_none());
    assert_eq!(after.periods.len(), 1);
    assert!(after.periods[0].end_ms.is_none());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn exhaustion_after_hold_requires_a_new_read_in_the_same_episode() {
    let (f, router, token) = setup_debit("crossing_hold").await;
    select_payer(&f).await;
    change(&f, doc! {"suspended":true,"balance_credits":Credits::ZERO}).await;
    baseline(&f, 10).await;
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    let (_, held) = read().await;
    assert_eq!(held["reason_code"], "wallet_on_hold");
    assert_eq!(held["restricted_since_revision"], "1");
    change(&f, doc! {"suspended":false}).await;
    f.provider.balance_readback.store(false, Ordering::SeqCst);
    let at = Utc::now();
    assert_eq!(
        standing::CLOCK.scope(at, read()).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(count(&f).await, 1);
    f.provider.balance_readback.store(true, Ordering::SeqCst);
    let (_, exhausted) = standing::CLOCK
        .scope(at + Duration::seconds(5), read())
        .await;
    assert_eq!(exhausted["reason_code"], "credits_exhausted");
    assert_eq!(exhausted["standing_revision"], "2");
    assert_eq!(
        exhausted["restricted_since_revision"],
        held["restricted_since_revision"]
    );
    assert_eq!(history(&f).await.periods.len(), 1);
    assert_eq!(read().await.0, StatusCode::OK);
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), 3);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn partial_refresh_releases_positive_credit_but_cannot_renew_exhaustion() {
    for (settled, waiting) in [(10, false), (20, false), (20, true)] {
        let (f, router, token) = setup_debit("crossing_renewal").await;
        select_payer(&f).await;
        baseline(&f, 10).await;
        pending(&f, Utc::now().timestamp_millis()).await;
        let path = format!("/standing/{}", f.owner);
        let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
        let (code, first) = read().await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(first["reason_code"], "credits_exhausted");
        assert_eq!(first["standing_revision"], "1");
        let rows = f.db.collection::<Document>(USAGE);
        rows.insert_one(delivery_row(&wallet(&f).await, BillingMetric::Requests))
            .await
            .unwrap();
        if waiting {
            refresh(&f, 0).await;
            assert_eq!(read().await.0, StatusCode::SERVICE_UNAVAILABLE);
            assert!(history(&f).await.crossing.is_some());
        }
        provider(&f, settled, 0);
        refresh(&f, 0).await;
        assert!(!has_pair(&f).await);
        assert_eq!(
            wallet(&f).await.pending_lago_debits,
            Credits::from_whole(10)
        );
        let at = Utc::now() + Duration::seconds(1);
        let reads = f.provider.reads.load(Ordering::SeqCst);
        let usage_reads = f.provider.usage_reads.load(Ordering::SeqCst);
        if settled > 10 {
            // Refresh itself clears any pending claim, before the next GET.
            assert!(history(&f).await.crossing.is_none());
        }
        let (code, body) = standing::CLOCK.scope(at, read()).await;
        let after = history(&f).await;
        assert_eq!(after.periods.len(), 1);
        if settled > 10 {
            assert_eq!(code, StatusCode::OK, "{body}");
            assert_eq!(body["reason_code"], "ok");
            assert_eq!(body["standing_revision"], "2");
            assert_eq!(
                body.get("restricted_since_revision"),
                Some(&serde_json::Value::Null)
            );
            assert_eq!(after.periods[0].end_ms, Some(at.timestamp_millis()));
            assert_eq!(count(&f).await, 2);
        } else {
            assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(count(&f).await, 1);
            assert!(after.periods[0].end_ms.is_none());
        }
        assert_eq!(f.provider.reads.load(Ordering::SeqCst), reads);
        assert_eq!(f.provider.usage_reads.load(Ordering::SeqCst), usage_reads);
        rows.update_many(doc! {}, doc! {"$set":{"lago_acked":true}})
            .await
            .unwrap();
        refresh(&f, 10).await;
        assert!(has_pair(&f).await);
        let (code, body) = standing::CLOCK
            .scope(at + Duration::seconds(6), read())
            .await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(
            body["standing_revision"],
            if settled > 10 { "2" } else { "1" }
        );
        assert_eq!(history(&f).await.periods[0].end_ms, after.periods[0].end_ms);
        assert_eq!(count(&f).await, if settled > 10 { 2 } else { 1 });
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn gift_releases_a_published_restriction_without_a_pair_during_outage() {
    let (f, router, token) = setup_debit("crossing_gift_release").await;
    select_payer(&f).await;
    baseline(&f, 10).await;
    pending(&f, Utc::now().timestamp_millis()).await;
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    assert_eq!(read().await.1["reason_code"], "credits_exhausted");
    f.db.collection::<Document>(USAGE)
        .insert_one(delivery_row(&wallet(&f).await, BillingMetric::Requests))
        .await
        .unwrap();
    refresh(&f, 0).await;
    assert!(!has_pair(&f).await);
    f.provider.balance_readback.store(false, Ordering::SeqCst);
    let reads = f.provider.reads.load(Ordering::SeqCst);
    let usage_reads = f.provider.usage_reads.load(Ordering::SeqCst);
    let at = Utc::now() + Duration::seconds(1);
    assert_eq!(
        standing::CLOCK.scope(at, read()).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(history(&f).await.crossing.is_some());
    issue_gift(&f, bson::DateTime::from_chrono(at)).await;
    let (code, body) = standing::CLOCK.scope(at, read()).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["reason_code"], "ok");
    assert_eq!(body["standing_revision"], "2");
    assert_eq!(
        body.get("restricted_since_revision"),
        Some(&serde_json::Value::Null)
    );
    let after = history(&f).await;
    assert!(after.crossing.is_none());
    assert_eq!(after.periods[0].end_ms, Some(at.timestamp_millis()));
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), reads);
    assert_eq!(f.provider.usage_reads.load(Ordering::SeqCst), usage_reads);
    assert_eq!(count(&f).await, 2);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn first_observation_after_receiver_setup_owns_the_crossing_time() {
    for worker in [false, true] {
        let f = fixture("crossing_activation").await;
        let (_, billing, _, _, _) = ready_fact(&f).await;
        change(&f, doc! {"balance_credits":Credits::from_pico(1).unwrap()}).await;
        assert!(billing.apply_sandbox_usage().await.unwrap());
        assert!(history(&f).await.crossing.is_none());
        let (f, router, token) = configure(Fixture { billing, ..f }).await;
        enable(&f).await;
        select_payer(&f).await;
        let at = Utc::now() + Duration::seconds(20);
        if worker {
            standing::CLOCK
                .scope(at, Worker::default().pass(&f.billing))
                .await
                .unwrap();
        } else {
            assert_eq!(
                standing::CLOCK.scope(at, status(&router, &token, &f)).await,
                StatusCode::SERVICE_UNAVAILABLE
            );
        }
        let pending = history(&f).await;
        assert_eq!(pending.crossing.unwrap().at_ms, at.timestamp_millis());
        assert!(pending.periods.is_empty());
        assert_eq!(count(&f).await, 0);
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn standing_and_first_pair_wait_for_the_activated_fleet() {
    use crate::services::billing::sandbox_usage::fleet;
    let (f, router, token) = setup_debit("standing_fleet").await;
    select_payer(&f).await;
    let read = || status(&router, &token, &f);
    assert_eq!(read().await, StatusCode::OK);
    let rollouts = f.db.collection::<Document>("security_rollouts");
    let activation = rollouts
        .find_one_and_delete(doc! {"capability":fleet::CAPABILITY})
        .await
        .unwrap()
        .unwrap();
    provider(&f, 10, 0);
    refresh(&f, 10).await;
    assert_eq!(wallet(&f).await.balance_credits, Credits::ZERO);
    assert!(!has_pair(&f).await);
    assert_eq!(read().await, StatusCode::SERVICE_UNAVAILABLE);
    Worker::default().pass(&f.billing).await.unwrap();
    assert!(history(&f).await.crossing.is_none());
    assert_eq!(count(&f).await, 1);
    rollouts.insert_one(activation).await.unwrap();
    refresh(&f, 10).await;
    assert!(has_pair(&f).await);
    assert_eq!(read().await, StatusCode::OK);
    assert_eq!(history(&f).await.periods.len(), 1);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn ordinary_topup_after_receiver_removal_credits_the_wallet_and_clears_the_pair() {
    use crate::services::{
        audit_service::AuditActor,
        billing::{ledger, sandbox_settings, sandbox_usage::fleet},
    };

    let (mut f, router, token) = setup_debit("ordinary_topup_after_disable").await;
    select_payer(&f).await;
    assert_eq!(status(&router, &token, &f).await, StatusCode::OK);
    provider(&f, 10, 0);
    refresh(&f, 0).await;
    sandbox_settings::update(
        &f.db,
        &f.service.id,
        Some(f.producer.id()),
        1,
        sandbox_settings::StandingUpdate {
            receiver: Some(None),
            limit: Some(None),
        },
        &AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&f.owner)),
        ledger::TEST_BILLING_LEDGER_HMAC_KEY.as_slice(),
    )
    .await
    .unwrap();
    Arc::make_mut(&mut f.billing.config).sandbox_usage = Config::default();
    assert!(has_pair(&f).await);
    assert_eq!(
        f.db.collection::<Document>("security_rollouts")
            .delete_one(doc! {"capability":fleet::CAPABILITY})
            .await
            .unwrap()
            .deleted_count,
        1
    );

    provider(&f, 20, 0);
    let lago = f.billing.lago_client();
    let outcome = webhook::handle_lago_webhook_event(
        &f.db,
        lago.as_deref(),
        "invoice.paid_credit_added",
        &json!({"external_customer_id":&f.owner,"invoice":{"lago_id":"topup"}}),
        f.billing.config.billing_rate_cache_ttl_secs,
    )
    .await
    .unwrap();
    assert_eq!(outcome.action, webhook::LagoWebhookAction::WalletRefreshed);
    assert_eq!(wallet(&f).await.balance_credits, Credits::from_whole(20));
    assert!(!has_pair(&f).await);
    f.db.drop().await.unwrap();
}
