use super::super::{raw_delivery_classification::delivery_row, raw_eligibility::ready_fact};
use super::*;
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
    let (f, router, token) = configure(Fixture { billing, ..f }).await;
    enable(&f).await;
    select_payer(&f).await;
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
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), 1);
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
