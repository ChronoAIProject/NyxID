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
    enable(&f).await;
    select_payer(&f).await;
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

#[tokio::test]
async fn same_pair_positive_waits_for_late_usage_or_ten_minutes() {
    for late in [true, false] {
        let (f, router, token) = setup_debit("crossing_lag").await;
        select_payer(&f).await;
        baseline(&f, 10).await;
        let at = Utc::now();
        pending(&f, at.timestamp_millis()).await;
        refresh(&f, 0).await;
        let read = || status(&router, &token, &f);
        assert_eq!(read().await, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(count(&f).await, 0);
        assert!(history(&f).await.periods.is_empty());
        if late {
            refresh(&f, 10).await;
            assert_eq!(
                standing::CLOCK
                    .scope(at + Duration::seconds(10), read())
                    .await,
                StatusCode::OK
            );
            let periods = history(&f).await.periods;
            assert_eq!(periods.len(), 1);
            assert_eq!(periods[0].start_ms, at.timestamp_millis());
        } else {
            standing::CLOCK
                .scope(at + Duration::seconds(599), refresh(&f, 0))
                .await;
            assert!(history(&f).await.crossing.is_some());
            standing::CLOCK
                .scope(at + Duration::seconds(600), refresh(&f, 0))
                .await;
            assert!(history(&f).await.periods.is_empty());
            assert_eq!(read().await, StatusCode::OK);
        }
        assert!(history(&f).await.crossing.is_none());
        f.db.drop().await.unwrap();
    }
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
