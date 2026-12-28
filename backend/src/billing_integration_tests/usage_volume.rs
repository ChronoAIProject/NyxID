use super::usage::meter;
use super::*;
use crate::handlers::billing::{self, BillingUsageResponse, UsageQuery};
use crate::models::credits::Credits;
use crate::models::usage_meter::{UsageFunding, UsageStatus};
use crate::models::usage_rollup_state::{COLLECTION_NAME as STATE, STATE_ID};
use crate::services::billing::usage_rollup::{self, allowance_index, hour};
use crate::test_utils::test_auth_user;
use axum::extract::{Query, State};
use chrono::{DateTime, Duration, Utc};

fn settled(owner: &str, at: DateTime<Utc>) -> UsageMeterRow {
    let mut row = meter(owner, 7);
    row.created_at = at;
    row.transaction_id = format!("{}:platform", row.billing_request_id);
    row.released = true;
    row.lago_acked = true;
    row.api_key_id = Some(Uuid::new_v4().to_string());
    row.assistant_source = Some("other".into());
    row.model = Some("Selected model".into());
    row.requested_model_label = row.model.clone();
    row.funding = Some(UsageFunding {
        settled: true,
        total_charge: Some(Credits::from_pico(7_000_007).unwrap()),
        wallet_funded: Some(Credits::from_pico(4_000_004).unwrap()),
        grant_funded: Some(Credits::from_pico(2_000_002).unwrap()),
        allowance_funded: Some(Credits::from_pico(1_000_001).unwrap()),
        allowance_funded_quantity: Some(1),
        ..Default::default()
    });
    row
}

async fn build_index(db: &mongodb::Database) {
    let shutdown = crate::services::shutdown::Runtime::default();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        allowance_index::INDEX.start(db.clone(), &shutdown),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(allowance_index::ready(db).await);
}

async fn read(app: &crate::AppState, owner: &str, query: UsageQuery) -> BillingUsageResponse {
    billing::get_usage(State(app.clone()), test_auth_user(owner), Query(query))
        .await
        .unwrap()
        .0
}

fn amounts(answer: &BillingUsageResponse) -> std::collections::BTreeMap<String, [i128; 9]> {
    let mut result = std::collections::BTreeMap::new();
    for row in &answer.rows {
        let key = serde_json::json!([
            row.service_slug,
            row.service_id,
            row.metric,
            row.layer,
            row.model,
            row.day
        ])
        .to_string();
        let sums = result.entry(key).or_insert([0; 9]);
        for (sum, value) in sums.iter_mut().zip([
            i128::from(row.events),
            i128::from(row.quantity),
            i128::from(row.requests),
            i128::from(row.bytes),
            i128::from(row.allowance_quantity),
            row.estimated_credits.unwrap_or_default().pico(),
            row.wallet_credits.unwrap_or_default().pico(),
            row.grant_credits.unwrap_or_default().pico(),
            row.allowance_credits.unwrap_or_default().pico(),
        ]) {
            *sum += value;
        }
    }
    result
}

#[tokio::test]
async fn owner_volume_matches_raw_windows_days_and_exact_funding() {
    let db = connect_test_database("owner_usage_volume").await.unwrap();
    let owner = insert_owner(&db).await;
    let app = billing_route_state(db.clone(), Arc::new(FakeLago::default()), 0);
    usage_rollup::ensure_indexes(&db).await.unwrap();
    build_index(&db).await;
    let meters = db.collection::<UsageMeterRow>(USAGE_METER);
    let now = Utc::now();
    let at = hour(now) - Duration::hours(3);
    let from = at - Duration::hours(2) + Duration::minutes(15);
    let to = at + Duration::minutes(35);
    let mut rows = [
        from - Duration::milliseconds(1),
        from,
        at - Duration::hours(1),
        at,
        to - Duration::milliseconds(1),
        to,
        at - Duration::days(2),
        at - Duration::days(10),
        at - Duration::days(29),
        at - Duration::days(31),
    ]
    .into_iter()
    .map(|time| settled(&owner, time))
    .collect::<Vec<_>>();
    rows.push(settled(&Uuid::new_v4().to_string(), at));
    let mut reported = settled(&owner, at - Duration::hours(1));
    reported.model = None;
    reported.reported_model = Some("Reported model".into());
    reported.requested_model_label = reported.reported_model.clone();
    rows.push(reported);
    let mut free = meter(&owner, 11);
    free.model = None;
    free.created_at = at - Duration::hours(1);
    free.wallet_id = None;
    free.metric = BillingMetric::Requests;
    free.service_slug = Some("free".into());
    free.status = UsageStatus::DeadLetter;
    rows.push(free.clone());
    let mut ignored = meter(&owner, 17);
    ignored.created_at = free.created_at;
    ignored.wallet_id = None;
    ignored.status = UsageStatus::DeadLetter;
    ignored.forwarded = false;
    rows.push(ignored);
    let mut legacy = settled(&owner, at - Duration::hours(1));
    legacy.lago_metric_code = "legacy".into();
    legacy.funding = Some(UsageFunding {
        settled: true,
        credits_per_unit_pico: Some(3),
        ..Default::default()
    });
    rows.push(legacy);
    meters.insert_many(rows).await.unwrap();
    while usage_rollup::fold_once(&db, now).await.unwrap() > 0 {}
    let mut pending = settled(&owner, free.created_at);
    pending.released = false;
    pending.funding = Some(UsageFunding {
        credits_per_unit_pico: Some(5),
        ..Default::default()
    });
    let mut missing = settled(&owner, free.created_at);
    missing.metric = BillingMetric::Bytes;
    let id = missing.id.clone();
    meters.insert_many([pending, missing]).await.unwrap();
    meters
        .update_one(doc! {"_id":id}, doc! {"$unset":{"rollup_pending":""}})
        .await
        .unwrap();

    for period in [Some("24h"), Some("7d"), Some("30d"), None] {
        for by_day in [false, true] {
            let query = || UsageQuery {
                period: period.map(str::to_owned),
                from: period.is_none().then(|| from.to_rfc3339()),
                to: period.is_none().then(|| to.to_rfc3339()),
                bucket: by_day.then(|| "day".into()),
                ..Default::default()
            };
            let raw = read(&app, &owner, query()).await;
            assert!(raw.rows.iter().all(|row| row.detail_retained));
            let report = billing::TEST_USAGE_EVENT_LIMIT
                .scope(1, read(&app, &owner, query()))
                .await;
            assert!(report.rows.iter().any(|row| row.summarized_for_volume
                && !row.detail_retained
                && row.model.as_deref() == Some("Selected model")
                && row.api_key_id.is_none()));
            let reported = report
                .rows
                .iter()
                .find(|row| {
                    row.summarized_for_volume && row.model.as_deref() == Some("Reported model")
                })
                .unwrap();
            assert_eq!(reported.allowance_quantity, 1);
            assert_eq!(reported.allowance_credits.unwrap().pico(), 1_000_001);
            assert!(
                report
                    .rows
                    .iter()
                    .any(|row| row.detail_retained && row.api_key_id.is_some())
            );
            assert_eq!(
                serde_json::to_value(&report.totals).unwrap(),
                serde_json::to_value(&raw.totals).unwrap()
            );
            assert_eq!(amounts(&report), amounts(&raw));
            assert!(report.totals.funding_pending);
            if period.is_none() {
                assert_eq!(report.covers_from, from);
                assert_eq!(report.covers_to, Some(to));
            }
        }
    }
}

#[tokio::test]
async fn owner_volume_keeps_detail_until_ready_and_retries_only_eligible_timeouts() {
    let db = connect_test_database("owner_usage_detail").await.unwrap();
    let owner = insert_owner(&db).await;
    let app = billing_route_state(db.clone(), Arc::new(FakeLago::default()), 0);
    usage_rollup::ensure_indexes(&db).await.unwrap();
    let at = hour(Utc::now()) - Duration::hours(2);
    db.collection::<UsageMeterRow>(USAGE_METER)
        .insert_one(settled(&owner, at))
        .await
        .unwrap();
    let query = || UsageQuery {
        from: Some((at - Duration::hours(1)).to_rfc3339()),
        to: Some((at + Duration::hours(1)).to_rfc3339()),
        ..Default::default()
    };
    let before = read(&app, &owner, query()).await;
    while usage_rollup::fold_once(&db, Utc::now()).await.unwrap() > 0 {}
    assert!(!allowance_index::ready(&db).await);
    let waiting = billing::TEST_USAGE_EVENT_LIMIT
        .scope(0, read(&app, &owner, query()))
        .await;
    assert_eq!(
        serde_json::to_vec(&waiting).unwrap(),
        serde_json::to_vec(&before).unwrap()
    );
    let timeout = billing::TEST_USAGE_TIMEOUT
        .scope(
            true,
            billing::get_usage(State(app.clone()), test_auth_user(&owner), Query(query())),
        )
        .await;
    assert!(matches!(
        timeout,
        Err(crate::errors::AppError::AdminUsageQueryTimeout)
    ));
    build_index(&db).await;
    let small = billing::TEST_USAGE_EVENT_LIMIT
        .scope(1, read(&app, &owner, query()))
        .await;
    assert_eq!(
        serde_json::to_vec(&small).unwrap(),
        serde_json::to_vec(&before).unwrap()
    );
    assert_eq!(small.rows[0].model_label.as_deref(), Some("Selected model"));
    assert!(small.rows[0].api_key_id.is_some());
    db.collection::<bson::Document>("billing_migrations")
        .insert_one(doc! { "_id": "exact-v2-rollups", "completed_at": bson::DateTime::now() })
        .await
        .unwrap();
    let retry = billing::TEST_USAGE_TIMEOUT
        .scope(true, read(&app, &owner, query()))
        .await;
    assert!(retry.rows[0].summarized_for_volume);
    assert_eq!(amounts(&retry), amounts(&small));
    for detailed in [
        UsageQuery {
            group_by: Some("day".into()),
            ..query()
        },
        UsageQuery {
            machine_id: Some(Uuid::new_v4().to_string()),
            ..query()
        },
        UsageQuery {
            job_id: Some(Uuid::new_v4().to_string()),
            ..query()
        },
    ] {
        let result = billing::TEST_USAGE_EVENT_LIMIT
            .scope(
                0,
                billing::TEST_USAGE_TIMEOUT.scope(
                    true,
                    billing::get_usage(State(app.clone()), test_auth_user(&owner), Query(detailed)),
                ),
            )
            .await;
        assert!(matches!(
            result,
            Err(crate::errors::AppError::AdminUsageQueryTimeout)
        ));
    }
    db.collection::<bson::Document>(STATE)
        .update_one(doc! {"_id":STATE_ID}, doc! {"$set":{"daily_ready":false}})
        .await
        .unwrap();
    let unready = billing::TEST_USAGE_EVENT_LIMIT
        .scope(0, read(&app, &owner, query()))
        .await;
    assert_eq!(
        serde_json::to_vec(&unready).unwrap(),
        serde_json::to_vec(&before).unwrap()
    );
}

#[tokio::test]
async fn owner_volume_retries_fold_between_raw_and_summary() {
    use tokio::sync::Notify;
    let db = connect_test_database("owner_usage_handover").await.unwrap();
    let owner = insert_owner(&db).await;
    let app = billing_route_state(db.clone(), Arc::new(FakeLago::default()), 0);
    usage_rollup::ensure_indexes(&db).await.unwrap();
    let at = hour(Utc::now()) - Duration::hours(2);
    build_index(&db).await;
    let meters = db.collection::<UsageMeterRow>(USAGE_METER);
    meters.insert_one(settled(&owner, at)).await.unwrap();
    while usage_rollup::fold_once(&db, Utc::now()).await.unwrap() > 0 {}
    meters.insert_one(settled(&owner, at)).await.unwrap();
    let baseline = read(&app, &owner, UsageQuery::default()).await;
    let raw_read = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let reader = billing::TEST_USAGE_READ_PAUSE.scope(
        std::cell::RefCell::new(Some((raw_read.clone(), resume.clone()))),
        billing::TEST_USAGE_EVENT_LIMIT.scope(0, read(&app, &owner, UsageQuery::default())),
    );
    let worker = async {
        raw_read.notified().await;
        assert_eq!(usage_rollup::fold_once(&db, Utc::now()).await.unwrap(), 1);
        resume.notify_one();
    };
    let (report, ()) = tokio::join!(reader, worker);
    assert!(report.rows.iter().all(|row| row.summarized_for_volume));
    assert_eq!(amounts(&baseline), amounts(&report));
}

#[tokio::test]
async fn owner_volume_keeps_details_when_index_disappears_during_a_read() {
    use tokio::sync::Notify;
    let db = connect_test_database("owner_usage_index_handover")
        .await
        .unwrap();
    let owner = insert_owner(&db).await;
    let app = billing_route_state(db.clone(), Arc::new(FakeLago::default()), 0);
    usage_rollup::ensure_indexes(&db).await.unwrap();
    build_index(&db).await;
    let meters = db.collection::<UsageMeterRow>(USAGE_METER);
    meters
        .insert_one(settled(&owner, hour(Utc::now()) - Duration::hours(2)))
        .await
        .unwrap();
    while usage_rollup::fold_once(&db, Utc::now()).await.unwrap() > 0 {}
    let raw_read = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let reader = billing::TEST_USAGE_READ_PAUSE.scope(
        std::cell::RefCell::new(Some((raw_read.clone(), resume.clone()))),
        billing::TEST_USAGE_EVENT_LIMIT.scope(0, read(&app, &owner, UsageQuery::default())),
    );
    let drop_index = async {
        raw_read.notified().await;
        meters.drop_index(allowance_index::NAME).await.unwrap();
        resume.notify_one();
    };
    let (report, ()) = tokio::join!(reader, drop_index);
    assert_eq!(report.totals.events, 1);
    assert!(report.rows[0].detail_retained);
}
