#[path = "raw_custody/timing.rs"]
mod timing;
#[path = "raw_custody/body.rs"]
mod transport_body;
use transport_body::assert_bodyless_requests_refuse_payloads;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header as http_header},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;
use crate::{
    models::sandbox_usage::{
        application::COLLECTION_NAME as APPLICATIONS,
        completeness::COLLECTION_NAME as COMPLETENESS, event::COLLECTION_NAME as EVENTS,
    },
    services::billing::sandbox_usage::{
        self, Config, Error, READ_SCOPE, WRITE_SCOPE, completeness, contract::digest, cursors,
        custody,
    },
};

pub(super) const NAMESPACE: &str = "fixture-producer";
pub(super) const ISSUER: &str = "https://identity.example";

pub(super) fn header(owner: &str, stream: &str, sequence: u64, previous: Option<String>) -> Value {
    json!({
        "schema_version": 1, "basis": "allocated", "metric_definition_version": "allocated-v1",
        "algorithm_version": "lifecycle-minute-split-v1",
        "producer_namespace": NAMESPACE, "stream_id": stream,
        "event_id": Uuid::new_v4().to_string(), "sequence": sequence.to_string(),
        "previous_event_digest": previous, "owner_ref": {"issuer":ISSUER,"subject":owner,"kind":"user"},
        "sandbox_id":"sandbox-fixture", "source_epoch":"00000000-0000-4000-8000-0000000001a9",
        "source_refs":[{"kind":"lifecycle","id":"source-fixture","revision":"1","part":"0"}],
        "source_digest":"a".repeat(64),
        "observed_at_ms":"1000", "source_cutoff_ms":"1000", "produced_at_ms":"1000",
    })
}

pub(super) fn opening_event(owner: &str, stream: &str) -> Value {
    let mut opening = header(owner, stream, 1, None);
    opening["kind"] = json!("stream_open");
    opening["opening"] = json!({
        "first_source":opening["source_refs"][0].clone(),
        "capture_start_ms":"0","tracking_started_at_ms":"0",
        "complete_lifecycle":true,"historical_missing_ranges":[],
    });
    opening
}

pub(super) fn usage_fact() -> Value {
    let observed = json!({
        "quality":"observed", "expected_binding_ms":"1000","covered_binding_ms":"1000","missing_reason":null,
    });
    let absent = json!({
        "quality":"observed", "expected_binding_ms":"0","covered_binding_ms":"0","missing_reason":null,
    });
    json!({
        "fact_id":Uuid::new_v4().to_string(), "evidence_revision":"1",
        "bucket_start_ms":"0","start_ms":"0","end_ms":"1000",
        "resource":{"runtime_id":"runtime-fixture","runtime_generation":"1","home_id":null,"home_generation":null},
        "allocation":{"cpu_millis":"1000","memory_mib":"256","disk_gib":"0"},
        "quantities":{"sandbox_cpu_millis_seconds":"1000","sandbox_memory_mib_seconds":"256","sandbox_disk_gib_seconds":"0"},
        "audit_time":{"compute_uptime_ms":"1000","retained_home_ms":"0"},
        "coverage":{"cpu":observed.clone(),"memory":observed,"disk":absent},
    })
}

#[tokio::test]
async fn raw_custody_repairs_out_of_order_delivery_and_fences_live_token_writes() {
    let f = fixture("sandbox-raw-custody").await;
    sandbox_usage::schema::migrate(&f.db).await.unwrap();
    let config = AppConfig {
        sandbox_usage: Config::test_ingest(NAMESPACE),
        jwt_issuer: ISSUER.into(),
        ..crate::test_utils::test_app_config()
    };
    let actor = f.producer.id();
    let jti = &f.producer.token_jti;
    let scopes = format!("{READ_SCOPE} {WRITE_SCOPE}");
    let accounts =
        f.db.collection::<Document>(crate::models::service_account::COLLECTION_NAME);
    accounts
        .update_one(doc! {"_id":actor}, doc! {"$set":{"allowed_scopes":&scopes}})
        .await
        .unwrap();
    let tokens =
        f.db.collection::<Document>(crate::models::service_account_token::COLLECTION_NAME);
    tokens
        .update_one(doc! {"jti":jti}, doc! {"$set":{"scope":&scopes}})
        .await
        .unwrap();

    assert!(matches!(
        sandbox_usage::authorize(&f.db, &config, actor, READ_SCOPE, jti, WRITE_SCOPE).await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        sandbox_usage::authorize(&f.db, &config, actor, WRITE_SCOPE, jti, READ_SCOPE).await,
        Err(Error::Forbidden)
    ));
    let writer = sandbox_usage::authorize(&f.db, &config, actor, WRITE_SCOPE, jti, WRITE_SCOPE)
        .await
        .unwrap();
    let reader = sandbox_usage::authorize(&f.db, &config, actor, READ_SCOPE, jti, READ_SCOPE)
        .await
        .unwrap();

    let stream = Uuid::new_v4().to_string();
    let opening = opening_event(&f.owner, &stream);
    let opening_bytes = serde_json::to_vec(&opening).unwrap();
    let mut late = header(&f.owner, &stream, 2, Some(digest(&opening_bytes)));
    late["kind"] = json!("usage");
    late["facts"] = json!([usage_fact()]);
    let event_id = late["event_id"].as_str().unwrap();
    let late_bytes = serde_json::to_vec(&late).unwrap();
    let (created, receipt) = custody::accept(&f.db, &writer, &late_bytes).await.unwrap();
    assert!(created);
    let receipt = serde_json::to_value(receipt).unwrap();
    assert_eq!(
        receipt.pointer("/processing/validation_reason"),
        Some(&json!("stream_not_open"))
    );
    assert_eq!(
        receipt.pointer("/receipt/payload_digest"),
        Some(&json!(digest(&late_bytes)))
    );
    let retrieved = custody::receipt(&f.db, &reader, event_id).await.unwrap();
    assert_eq!(serde_json::to_value(retrieved).unwrap(), receipt);

    let gap = serde_json::to_value(
        cursors::read(&f.db, &reader, &stream, None, b"fixture-cursor-key")
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(gap["contiguous_custody_sequence"], json!("0"));
    assert_eq!(gap["highest_received_sequence"], json!("2"));
    assert_eq!(gap["missing_ranges"], json!([{"first":"1","last":"1"}]));
    assert!(
        custody::accept(&f.db, &writer, &opening_bytes)
            .await
            .unwrap()
            .0
    );
    let full = serde_json::to_value(
        cursors::read(&f.db, &reader, &stream, None, b"fixture-cursor-key")
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(full["contiguous_custody_sequence"], json!("2"));
    assert_eq!(full["custody_chain_head"], json!(digest(&late_bytes)));
    assert_eq!(full["missing_ranges"], json!([]));

    let (created, replay) = custody::accept(&f.db, &writer, &late_bytes).await.unwrap();
    assert!(!created);
    assert_eq!(
        serde_json::to_value(replay).unwrap()["receipt"],
        receipt["receipt"]
    );

    let mut reformatted = late_bytes.clone();
    reformatted.push(b'\n');
    assert!(matches!(
        custody::accept(&f.db, &writer, &reformatted).await,
        Err(Error::PayloadConflict)
    ));
    let mut conflict = late.clone();
    conflict["event_id"] = json!(Uuid::new_v4().to_string());
    let namespace_conflict = serde_json::to_vec(&conflict).unwrap();
    assert!(matches!(
        custody::accept(&f.db, &writer, &namespace_conflict).await,
        Err(Error::SequenceConflict)
    ));
    conflict["producer_namespace"] = json!("other-fixture-namespace");
    let namespace_conflict = serde_json::to_vec(&conflict).unwrap();
    assert!(matches!(
        custody::accept(&f.db, &writer, &namespace_conflict).await,
        Err(Error::Forbidden)
    ));
    conflict["producer_namespace"] = json!(NAMESPACE);
    conflict["owner_ref"]["issuer"] = json!("https://untrusted.example");
    let issuer_conflict = serde_json::to_vec(&conflict).unwrap();
    assert!(matches!(
        custody::accept(&f.db, &writer, &issuer_conflict).await,
        Err(Error::Forbidden)
    ));

    let source = &late["source_refs"][0];
    let fact = &late["facts"][0];
    let statement_id = Uuid::new_v4().to_string();
    let interval = json!({"start_ms":"0","end_ms":"1000"});
    let compute = json!({"id":"runtime-fixture","generation":"1"});
    let contributions: Vec<_> = ["cpu", "memory"].into_iter().map(|dimension| json!({
        "dimension":dimension,"resource":compute,"interval":interval,"kind":"lifecycle",
        "binding_revisions":[source["revision"]],"facts":[fact["fact_id"]],"coverage":"observed",
    })).collect();
    let statement = json!({
        "schema_version":1,"statement_id":statement_id,"revision":"1","previous_statement_digest":null,
        "producer_namespace":NAMESPACE,"sandbox_id":late["sandbox_id"],"source_epoch":late["source_epoch"],
        "owner":late["owner_ref"],"basis":"allocated","minute_start_ms":"0","scope":interval,
        "start_boundary":"birth","end_boundary":"retirement","capture_revision":"1",
        "projected_revision":"1","capture_through_ms":"1000","measured_mapping_revision":null,
        "producer_hold":null,
        "positions":[{"basis":"allocated","stream_id":stream,"sequence":"2","digest":digest(&late_bytes)}],
        "timeline":[{"interval":interval,"source_revision":"1","source_digest":late["source_digest"],
            "compute":compute,"home":null}],
        "facts":[{"stream_id":stream,"fact_id":fact["fact_id"],"event_id":event_id,
            "event_digest":digest(&late_bytes),"evidence_revision":"1"}],
        "contributions":contributions,
    });
    let statement_bytes = serde_json::to_vec(&statement).unwrap();
    let (created, accepted) = completeness::accept(&f.db, &writer, &statement_bytes)
        .await
        .unwrap();
    assert!(created);
    let accepted = serde_json::to_value(accepted).unwrap();
    assert_eq!(accepted["validation"]["status"], json!("pending"));
    let loaded = completeness::receipt(&f.db, &reader, &statement_id)
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(loaded).unwrap(), accepted);
    let (created, replay) = completeness::accept(&f.db, &writer, &statement_bytes)
        .await
        .unwrap();
    assert!(!created);
    assert_eq!(serde_json::to_value(replay).unwrap(), accepted);

    let mut changed_bytes = statement_bytes.clone();
    changed_bytes.push(b' ');
    assert!(matches!(
        completeness::accept(&f.db, &writer, &changed_bytes).await,
        Err(Error::StatementConflict)
    ));

    assert!(
        sandbox_usage::validation::process(&f.db, ISSUER)
            .await
            .unwrap()
    );
    let still_pending = completeness::receipt(&f.db, &reader, &statement_id)
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(still_pending).unwrap(), accepted);
    f.db.collection::<Document>(COMPLETENESS)
        .update_one(
            doc! {"statement_id":&statement_id},
            doc! {"$set":{"next_attempt_at":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    assert!(
        sandbox_usage::validation::process(&f.db, ISSUER)
            .await
            .unwrap()
    );
    let validated = completeness::receipt(&f.db, &reader, &statement_id)
        .await
        .unwrap();
    let validated = serde_json::to_value(validated).unwrap();
    assert_eq!(validated["receipt"], accepted["receipt"]);
    assert_eq!(validated["validation"]["status"], "validated");

    let replacement_id = Uuid::new_v4().to_string();
    let mut replacement = statement;
    replacement["statement_id"] = json!(replacement_id);
    replacement["revision"] = json!("2");
    replacement["previous_statement_digest"] = json!(digest(&statement_bytes));
    let replacement = serde_json::to_vec(&replacement).unwrap();
    let (created, _) = completeness::accept(&f.db, &writer, &replacement)
        .await
        .unwrap();
    assert!(created);
    assert!(
        sandbox_usage::validation::process(&f.db, ISSUER)
            .await
            .unwrap()
    );
    for (id, status) in [
        (&statement_id, "superseded"),
        (&replacement_id, "validated"),
    ] {
        let result = completeness::receipt(&f.db, &reader, id).await.unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap()["validation"]["status"],
            status
        );
    }

    tokens
        .update_one(doc! {"jti":jti}, doc! {"$set":{"revoked":true}})
        .await
        .unwrap();
    assert!(matches!(
        custody::accept(&f.db, &writer, &late_bytes).await,
        Err(Error::Forbidden)
    ));
    f.db.drop().await.unwrap();
}

pub(super) async fn call_raw(
    router: &Router,
    token: Option<&str>,
    method: &str,
    path: &str,
    bytes: Vec<u8>,
) -> (StatusCode, Value) {
    let (status, body) = call_raw_bytes(router, token, method, path, bytes).await;
    (status, serde_json::from_slice(&body).unwrap())
}

pub(super) async fn call_raw_bytes(
    router: &Router,
    token: Option<&str>,
    method: &str,
    path: &str,
    bytes: Vec<u8>,
) -> (StatusCode, axum::body::Bytes) {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/api/v1/billing/sandboxes{path}"));
    if let Some(token) = token {
        request = request.header(http_header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if !bytes.is_empty() {
        request = request.header(http_header::CONTENT_TYPE, "application/json");
    }
    let response = router
        .clone()
        .oneshot(request.body(Body::from(bytes)).unwrap())
        .await
        .unwrap();
    assert_eq!(
        response.headers()[http_header::CACHE_CONTROL],
        "private, no-store"
    );
    assert!(!response.headers().contains_key(http_header::ETAG));
    let status = response.status();
    let body = to_bytes(response.into_body(), sandbox_usage::contract::MAX_BODY)
        .await
        .unwrap();
    (status, body)
}

#[tokio::test]
async fn mounted_raw_custody_recovers_receipts_and_enforces_transport_bounds() {
    let f = fixture("sandbox_raw_routes").await;
    let config = AppConfig {
        sandbox_usage: Config::test_ingest(NAMESPACE),
        jwt_issuer: ISSUER.into(),
        billing_enabled: false,
        billing_fail_closed: true,
        ..crate::test_utils::test_app_config()
    };
    let state = crate::test_utils::test_app_state_with_config(f.db.clone(), config);
    let scopes = format!("{READ_SCOPE} {WRITE_SCOPE}");
    let actor = f.producer.id();
    let (token, jti) = crate::crypto::jwt::generate_service_account_token(
        &state.jwt_keys,
        &state.config,
        actor,
        &scopes,
        3600,
        0,
    )
    .unwrap();
    f.db.collection::<Document>(crate::models::service_account::COLLECTION_NAME)
        .update_one(doc! {"_id":actor}, doc! {"$set":{"allowed_scopes":&scopes}})
        .await
        .unwrap();
    f.db.collection::<Document>(crate::models::service_account_token::COLLECTION_NAME)
        .update_one(
            doc! {"jti":&f.producer.token_jti},
            doc! {"$set":{"jti":&jti,"scope":&scopes}},
        )
        .await
        .unwrap();
    let bearer = token.as_str();
    let token = Some(bearer);
    let (_, mounted) = crate::routes::build_router();
    let mut disabled = state.clone();
    disabled.config.sandbox_usage = Config::default();
    assert_eq!(
        call_raw(
            &mounted.clone().with_state(disabled),
            token,
            "OPTIONS",
            "/usage-events",
            vec![]
        )
        .await,
        (StatusCode::NOT_FOUND, json!({"error":"feature_disabled"}))
    );
    let router = mounted.with_state(state);
    assert_eq!(
        call_raw(&router, token, "OPTIONS", "/usage-events", vec![]).await,
        (
            StatusCode::OK,
            json!({"schema_versions":[1,2],"receipt_version":1,"completeness_version":1})
        )
    );

    let stream = Uuid::new_v4().to_string();
    let opening = opening_event(&f.owner, &stream);
    let receipt_path = format!("/usage-receipts/{}", opening["event_id"].as_str().unwrap());
    assert_eq!(
        call_raw(&router, None, "GET", &receipt_path, vec![]).await,
        (StatusCode::UNAUTHORIZED, json!({"error":"unauthorized"}))
    );
    assert_eq!(
        call_raw(&router, token, "GET", &receipt_path, vec![]).await,
        (StatusCode::NOT_FOUND, json!({"error":"not_found"}))
    );

    assert_bodyless_requests_refuse_payloads(&router, bearer, &receipt_path, &stream).await;

    let mut bytes = serde_json::to_vec(&opening).unwrap();
    bytes.resize(sandbox_usage::contract::MAX_BODY + 1, b' ');
    assert_eq!(
        call_raw(&router, token, "POST", "/usage-events", bytes.clone()).await,
        (
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"error":"invalid_request"})
        )
    );
    bytes.pop();
    let (status, _) = call_raw(&router, token, "POST", "/usage-events", bytes.clone()).await;
    assert_eq!(status, StatusCode::CREATED);

    // The producer can recover custody after losing the POST response.
    let (status, loaded) = call_raw(&router, token, "GET", &receipt_path, vec![]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(loaded["receipt"]["payload_digest"], json!(digest(&bytes)));
    assert_eq!(loaded["receipt"]["custody"], json!("persisted"));
    assert_eq!(
        call_raw(&router, token, "POST", "/usage-events", bytes).await,
        (StatusCode::OK, loaded)
    );
    let bad_query = format!("/usage-cursors/{stream}?page=one&page=two");
    assert_eq!(
        call_raw(&router, token, "GET", &bad_query, vec![]).await,
        (StatusCode::BAD_REQUEST, json!({"error":"invalid_request"}))
    );
    for (collection, expected) in [(EVENTS, 1), (APPLICATIONS, 0)] {
        let count =
            f.db.collection::<Document>(collection)
                .count_documents(doc! {})
                .await
                .unwrap();
        assert_eq!(count, expected, "{collection}");
    }
    assert_cursor_snapshot_repair(&router, token, &f.owner, &stream).await;
    f.db.drop().await.unwrap();
}

async fn assert_cursor_snapshot_repair(
    router: &Router,
    token: Option<&str>,
    owner: &str,
    stream: &str,
) {
    let submit = |sequence| {
        let mut event = header(owner, stream, sequence, Some("a".repeat(64)));
        event["kind"] = json!("usage");
        event["facts"] = json!([usage_fact()]);
        let bytes = serde_json::to_vec(&event).unwrap();
        call_raw(router, token, "POST", "/usage-events", bytes)
    };
    let gaps: Vec<_> = (2..=130)
        .step_by(2)
        .map(|sequence| json!({"first":sequence.to_string(), "last":sequence.to_string()}))
        .collect();
    for sequence in (3..=131).step_by(2) {
        let (status, _) = submit(sequence).await;
        assert_eq!(status, StatusCode::CREATED);
    }
    let path = format!("/usage-cursors/{stream}");
    let (status, first) = call_raw(router, token, "GET", &path, vec![]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["missing_ranges"], json!(gaps[..64]));
    assert_eq!(first["contiguous_custody_sequence"], json!("1"));
    assert_eq!(first["highest_received_sequence"], json!("131"));

    let next = first["next_page"].as_str().expect("second cursor page");
    let next_query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("page", next)
        .finish();
    let continuation = format!("{path}?{next_query}");
    let (status, last) = call_raw(router, token, "GET", &continuation, vec![]).await;
    assert_eq!(status, StatusCode::OK);
    let mut first_without_gaps = first.clone();
    first_without_gaps["missing_ranges"] = json!(gaps[64..]);
    first_without_gaps["next_page"] = Value::Null;
    assert_eq!(last, first_without_gaps);

    assert_eq!(submit(130).await.0, StatusCode::CREATED);
    assert_eq!(
        call_raw(router, token, "GET", &continuation, vec![]).await,
        (StatusCode::CONFLICT, json!({"error":"conflict"}))
    );
    let mut repaired = first;
    repaired["next_page"] = Value::Null;
    assert_eq!(
        call_raw(router, token, "GET", &path, vec![]).await,
        (StatusCode::OK, repaired)
    );
}
