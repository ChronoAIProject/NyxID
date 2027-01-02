use super::curation_tests::{Fixture, fixture, request, token};
use crate::{
    models::sandbox_usage::{
        completeness::COLLECTION_NAME as STATEMENTS, event::COLLECTION_NAME as EVENTS,
        stream::COLLECTION_NAME as STREAMS,
    },
    services::{billing::sandbox_usage, consent_service, key_service, oauth_client_service},
};
use axum::http::StatusCode;
use mongodb::bson::{DateTime, Document, doc};
use serde_json::{Value, json};
use uuid::Uuid;

const PATH: &str = "/api/v1/admin/billing/sandbox-usage/summary";

async fn read(f: &Fixture, query: &str) -> Value {
    let path = format!("{PATH}{query}");
    let (status, body) = request(&f.state, "GET", &path, &f.human_token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test]
async fn sandbox_summary_counts_replayed_intake_once_while_disabled() {
    let f = fixture("sandbox_summary_replay", false).await;
    let db = &f.state.db;
    sandbox_usage::schema::migrate(db).await.unwrap();
    db.collection::<Document>("downstream_services")
        .update_one(doc! {"_id": &f.service.id}, doc! {"$set": {"slug": "cma"}})
        .await
        .unwrap();
    db.collection::<Document>("service_accounts")
        .update_one(
            doc! {"_id": &f.sa.id},
            doc! {"$set": {"allowed_scopes": sandbox_usage::WRITE_SCOPE}},
        )
        .await
        .unwrap();
    db.collection::<Document>("sandbox_billing_settings")
        .insert_one(
            doc! {"_id": &f.service.id, "authorized_producer_service_account_id": &f.sa.id,
            "revision": 1_i64, "updated_at": DateTime::now()},
        )
        .await
        .unwrap();
    let producer = token(&f, None).await;
    let mut intake = f.state.clone();
    intake.config.sandbox_usage = sandbox_usage::Config::test_ingest("fixture-producer");
    let mut event: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/sandbox-usage-golden/c1-allocated-v2-open.json"
    ))
    .unwrap();
    event["owner_ref"]["issuer"] = json!(intake.config.jwt_issuer);
    for expected in [StatusCode::CREATED, StatusCode::OK] {
        let (status, body) = request(
            &intake,
            "POST",
            "/api/v1/billing/sandboxes/usage-events",
            &producer,
            Some(event.clone()),
        )
        .await;
        assert_eq!(status, expected, "{body}");
    }
    assert!(!f.state.config.billing_enabled && !f.state.config.sandbox_usage.ingest);
    let result = read(&f, "").await;
    assert_eq!(
        result["to"].as_i64().unwrap() - result["from"].as_i64().unwrap(),
        86_400_000
    );
    assert_eq!(result["rows"][0]["window"]["events"], 1);
    assert_eq!(result["rows"][0]["total"]["events"], 1);
    assert_eq!(result["rows"][0]["producer"], f.sa.id);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn sandbox_summary_groups_by_stream_producer_and_counts_current_receipt_states() {
    let f = fixture("sandbox_summary_groups", false).await;
    let db = &f.state.db;
    sandbox_usage::schema::migrate(db).await.unwrap();
    let producer = &f.sa.id;
    let other = Uuid::new_v4().to_string();
    for (stream, account, custody, highest) in [
        ("one", producer, 5, 5),
        ("gap", producer, 0, 4),
        ("two", &other, 1, 1),
    ] {
        db.collection::<Document>(STREAMS).insert_one(doc! {
            "_id": stream, "producer_id": account, "producer_namespace": "shared",
            "custody": custody, "highest": highest, "owner_id": &f.owner, "sandbox_id": "private",
        }).await.unwrap();
    }
    for (stream, sequence, ms, validation, reason, owner, financial) in [
        ("one", 1, 99, "validated", None, "resolved", "applied"),
        (
            "one",
            2,
            100,
            "pending",
            Some("source_gap"),
            "resolved",
            "held",
        ),
        (
            "one",
            3,
            101,
            "rejected",
            Some("invalid_evidence"),
            "rejected",
            "held",
        ),
        ("one", 4, 109, "validated", None, "resolved", "held"),
        ("one", 5, 110, "validated", None, "resolved", "applied"),
        (
            "gap",
            4,
            102,
            "pending",
            Some("stream_not_open"),
            "unresolved",
            "pending",
        ),
        ("two", 1, 105, "validated", None, "resolved", "shadow"),
    ] {
        db.collection::<Document>(EVENTS)
            .insert_one(doc! {
                "stream_id": stream, "sequence": sequence, "producer_namespace": "shared",
                "event_id": Uuid::new_v4().to_string(), "accepted_at": DateTime::from_millis(ms),
                "validation_status": validation, "validation_reason": reason, "owner_status": owner,
                "financial_status": financial, "hold_reason": "private", "payload": "private",
            })
            .await
            .unwrap();
    }
    for (namespace, ms) in [
        ("shared", 99),
        ("shared", 100),
        ("shared", 110),
        ("other", 105),
    ] {
        db.collection::<Document>(STATEMENTS)
            .insert_one(doc! {
                "statement_id": Uuid::new_v4().to_string(), "producer_id": producer,
                "producer_namespace": namespace, "accepted_at": DateTime::from_millis(ms),
                "revision": ms,
            })
            .await
            .unwrap();
    }

    // CI retains no snapshot history. A write on any test database can
    // advance the oldest timestamp while a summary yields between lookups.
    // Keep history only for these reads and restore it even on assertion failure.
    use futures::FutureExt;
    let admin = db.client().database("admin");
    let previous = admin
        .run_command(doc! {"setParameter":1, "minSnapshotHistoryWindowInSeconds": 30})
        .await
        .unwrap()
        .get("was")
        .unwrap()
        .clone();
    let result = std::panic::AssertUnwindSafe(check_receipt_states(&f, &other))
        .catch_unwind()
        .await;
    admin
        .run_command(doc! {"setParameter":1, "minSnapshotHistoryWindowInSeconds":previous})
        .await
        .unwrap();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
    db.drop().await.unwrap();
}

async fn check_receipt_states(f: &Fixture, other: &str) {
    let producer = &f.sa.id;
    let result = read(f, "?from=100&to=110&namespace=shared").await;
    let rows = result["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let second = rows.iter().find(|r| r["producer"] == other).unwrap();
    assert_eq!(second["window"]["events"], 1);
    assert_eq!(second["total"]["statements"], 0);
    assert_eq!(second["financial_status"], json!({"shadow": 1}));
    let first = rows
        .iter()
        .find(|r| r["producer"] == producer.as_str())
        .unwrap();
    assert_eq!(
        *first,
        json!({
            "producer": producer, "namespace": "shared", "streams": 2,
            "window": {"events": 4, "statements": 1, "first_accepted_at_ms": 100, "last_accepted_at_ms": 109},
            "total": {"events": 6, "statements": 3, "first_accepted_at_ms": 99, "last_accepted_at_ms": 110},
            "validation": [
                {"status":"pending","reason":"stream_not_open","count":1,"held":0},
                {"status":"pending","reason":"source_gap","count":1,"held":1},
                {"status":"validated","reason":null,"count":1,"held":1},
                {"status":"rejected","reason":"invalid_evidence","count":1,"held":1}
            ],
            "owner_status": {"resolved":2, "rejected":1, "unresolved":1},
            "financial_status": {"held":3,"pending":1}
        })
    );
    let filtered = read(f, &format!("?from=100&to=110&producer={producer}")).await;
    let rows = filtered["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1], *first);
    assert_eq!(rows[0]["namespace"], "other");
    assert_eq!(
        rows[0]["window"],
        json!({"events":0, "statements":1,
        "first_accepted_at_ms":null, "last_accepted_at_ms":null})
    );
    let quiet = read(f, &format!("?from=110&to=111&producer={other}")).await;
    assert_eq!(quiet["rows"][0]["streams"], 0);
    assert_eq!(quiet["rows"][0]["total"]["events"], 1);
    assert_eq!(quiet["rows"][0]["validation"], json!([]));
    assert_eq!(read(f, "?namespace=missing").await["rows"], json!([]));
}

#[tokio::test]
async fn sandbox_summary_validates_the_window_and_rejects_non_human_credentials() {
    let f = fixture("sandbox_summary_access", false).await;
    let db = &f.state.db;
    assert_eq!(read(&f, "?from=0&to=2678400000").await["rows"], json!([]));
    for query in [
        "from=1",
        "to=1",
        "from=3&to=3",
        "from=2&to=1",
        "from=0&to=2678400001",
        "from=-9223372036854775808&to=1",
        "producer=invalid",
        "namespace=",
        "namespace=%0A",
    ] {
        let (status, body) = request(
            &f.state,
            "GET",
            &format!("{PATH}?{query}"),
            &f.human_token,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query} {body}");
    }
    let key = key_service::create_api_key(
        db,
        &f.owner,
        "Summary test",
        "read",
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let scope = "account:read";
    let (client, _) = oauth_client_service::create_client(
        db,
        "Summary test",
        &[],
        "public",
        &f.owner,
        scope,
        scope,
        Default::default(),
        false,
        None,
        None,
        &[],
    )
    .await
    .unwrap();
    let grant = consent_service::grant_consent(db, &f.owner, &client.id, scope)
        .await
        .unwrap();
    let consent = consent_service::ensure_issuance_reference(db, &grant)
        .await
        .unwrap();
    let oauth = crate::crypto::jwt::generate_oauth_access_token_with_consent(
        &f.state.jwt_keys,
        &f.state.config,
        &Uuid::parse_str(&f.owner).unwrap(),
        scope,
        None,
        None,
        None,
        None,
        None,
        &client.id,
        Some(&consent),
    )
    .unwrap();
    for bearer in [token(&f, None).await, key.full_key, oauth] {
        let (status, body) = request(&f.state, "GET", PATH, &bearer, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }
    db.drop().await.unwrap();
}
