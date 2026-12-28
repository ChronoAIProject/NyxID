use super::*;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use tower::ServiceExt;

use crate::{
    models::saved_login_create_receipt::COLLECTION_NAME as RECEIPTS,
    services::saved_login_service::{
        receipt_create::{FLAG, READINESS},
        receipt_indexes,
    },
};

const ROUTE: &str = "/api/v1/saved-logins/creations";

fn request_id(issued: i64) -> String {
    format!("v1.{issued}.{}", Uuid::new_v4())
}

fn fresh_id() -> String {
    request_id(Utc::now().timestamp_millis())
}

fn login(label: &str) -> Value {
    json!({"label":label,"allowed_origins":["https://app.example.test"],
        "username":Uuid::new_v4().to_string(),"password":Uuid::new_v4().to_string()})
}

fn bearer(f: &Fixture, actor: &str) -> String {
    crate::crypto::jwt::generate_access_token(
        &f.state.jwt_keys,
        &f.state.config,
        &Uuid::parse_str(actor).unwrap(),
        "account:read account:write",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap()
}

async fn call(
    f: &Fixture,
    path: &str,
    actor: &str,
    method: &str,
    body: &Value,
) -> (StatusCode, Value) {
    let (_, api) = crate::routes::build_router_with_state(f.state.clone());
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {}", bearer(f, actor)))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = api
        .with_state(f.state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap_or(Value::Null)
    };
    (status, value)
}

async fn create(f: &Fixture, id: &str, payload: &Value) -> (StatusCode, Value) {
    call(
        f,
        ROUTE,
        &f.owner,
        "POST",
        &json!({"request_id":id,"login":payload}),
    )
    .await
}

async fn enable(f: &Fixture) {
    receipt_indexes::ensure_indexes(&f.state.db).await.unwrap();
    security_readiness_service::ready_test_replica(&f.state.db).await;
    set_flag(f, true).await;
}

async fn set_flag(f: &Fixture, enabled: bool) {
    feature_flag_service::set_platform_override(
        &f.state.db,
        FLAG,
        &feature_flag_service::FlagTarget::Global,
        enabled,
        &f.owner,
    )
    .await
    .unwrap();
}

async fn created_intent_count(f: &Fixture) -> u64 {
    f.state
        .db
        .collection::<Document>(INTENTS)
        .count_documents(doc! {"event.event_type":"saved_login_created"})
        .await
        .unwrap()
}

#[tokio::test]
async fn saved_login_lost_create_response_recovers_one_record() {
    let f = Fixture::new("saved_login_lost_create").await;
    enable(&f).await;
    let id = fresh_id();
    let mut payload = login("retry");
    let pasted = "gezd gnbv gy3t qojq";
    let normalized = "GEZDGNBVGY3TQOJQ";
    payload["totp_secret"] = json!(pasted);
    let (status, committed) = create(&f, &id, &payload).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(committed["has_totp"], true);
    let (status, recovered) = create(&f, &id, &payload).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(committed["id"], recovered["id"]);
    // Storage normalizes the key, but the receipt still binds the original text.
    payload["totp_secret"] = json!(normalized);
    assert_eq!(create(&f, &id, &payload).await.0, StatusCode::CONFLICT);
    for field in [
        "username",
        "password",
        "totp_secret",
        "fingerprint",
        "request_id",
    ] {
        assert!(recovered.get(field).is_none(), "write-only field {field}");
    }
    assert_eq!(f.rows(SAVED_LOGINS).await.len(), 1);
    assert_eq!(f.rows(RECEIPTS).await.len(), 1);
    assert_eq!(created_intent_count(&f).await, 1);
    security_effect_service::sweep(&f.state.db, &f.state.encryption_keys)
        .await
        .unwrap();
    security_effect_service::sweep(&f.state.db, &f.state.encryption_keys)
        .await
        .unwrap();
    let audit = f.audit_rows_for(&["saved_login_created"]).await;
    assert_eq!(audit.len(), 1);
    for text in [
        committed.to_string(),
        recovered.to_string(),
        serde_json::to_string(&f.rows(RECEIPTS).await).unwrap(),
        serde_json::to_string(&audit).unwrap(),
    ] {
        assert!(!text.contains(pasted) && !text.contains(normalized));
    }
    assert!(audit[0].get_i64("seq").is_ok_and(|seq| seq > 0));
    assert_eq!(
        audit[0]
            .get_document("event_data")
            .unwrap()
            .get_str("login_id")
            .unwrap(),
        recovered["id"].as_str().unwrap()
    );
}

#[tokio::test]
async fn saved_login_bad_setup_key_is_safe_to_correct_and_resubmit() {
    let f = Fixture::new("saved_login_bad_setup").await;
    enable(&f).await;
    let id = fresh_id();
    let mut payload = login("setup");
    payload["totp_secret"] = json!("otpauth://totp/test?secret=invalid-private-value!");
    let (status, body) = create(&f, &id, &payload).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "validation_error");
    assert_eq!(body["error_code"], 1008);
    assert!(
        body["message"]
            == "Validation error: Paste the setup key or the otpauth:// address that the site shows."
    );
    assert!(!body.to_string().contains("invalid-private-value"));
    assert!(f.rows(SAVED_LOGINS).await.is_empty());
    assert!(f.rows(RECEIPTS).await.is_empty());
    assert_eq!(created_intent_count(&f).await, 0);
    payload["totp_secret"] = json!("otpauth://totp/test?secret=gezd+gnbv-gy3t%20qojq");
    let (status, row) = create(&f, &id, &payload).await;
    assert_eq!(status, StatusCode::CREATED);
    let login = saved_login_service::get(&f.state.db, &f.owner, row["id"].as_str().unwrap())
        .await
        .unwrap();
    let code = saved_login_service::materialize(
        &f.state.encryption_keys,
        &login,
        "one_time_code",
        1_234_567_890,
    )
    .await
    .unwrap();
    assert!(code.as_str() == "919219");
}

#[tokio::test]
async fn saved_login_receipt_concurrent_requests_and_audit_rollback() {
    let f = Fixture::new("saved_login_receipt_race").await;
    enable(&f).await;
    let id = fresh_id();
    let payload = login("concurrent");
    let (left, right) = tokio::join!(create(&f, &id, &payload), create(&f, &id, &payload));
    let mut statuses = [left.0.as_u16(), right.0.as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 201]);
    assert_eq!(left.1["id"], right.1["id"]);
    f.reject_intents().await;
    let (status, _) = create(&f, &fresh_id(), &payload).await;
    assert!(status.is_server_error());
    assert_eq!(f.rows(SAVED_LOGINS).await.len(), 1);
    assert_eq!(f.rows(RECEIPTS).await.len(), 1);
    assert_eq!(created_intent_count(&f).await, 1);
}

#[tokio::test]
async fn saved_login_receipt_conflicts_replacement_and_deleted_result() {
    let f = Fixture::new("saved_login_receipt_replay").await;
    enable(&f).await;
    let id = fresh_id();
    let payload = login("first");
    let (status, first) = create(&f, &id, &payload).await;
    assert_eq!(status, StatusCode::CREATED);
    for (field, value) in [
        ("username", json!(Uuid::new_v4().to_string())),
        ("password", json!(Uuid::new_v4().to_string())),
        (
            "totp_secret",
            json!(totp_rs::Secret::generate().to_base32()),
        ),
        ("label", json!("different")),
    ] {
        let mut changed = payload.clone();
        changed[field] = value;
        let (status, body) = create(&f, &id, &changed).await;
        assert_eq!(status, StatusCode::CONFLICT, "changed field: {field}");
        assert_eq!(body["error"], "saved_login_create_conflict");
    }
    let path = format!("/api/v1/saved-logins/{}", first["id"].as_str().unwrap());
    assert_eq!(
        call(&f, &path, &f.owner, "PUT", &login("replacement"))
            .await
            .0,
        StatusCode::OK
    );
    let (status, replay) = create(&f, &id, &payload).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replay["label"], "replacement");
    assert_eq!(
        call(&f, &path, &f.owner, "DELETE", &Value::Null).await.0,
        StatusCode::NO_CONTENT
    );
    let (status, unavailable) = create(&f, &id, &payload).await;
    assert_eq!(status, StatusCode::GONE);
    assert_eq!(unavailable["error"], "saved_login_create_unavailable");
    assert_eq!(f.rows(RECEIPTS).await.len(), 1);
    assert!(f.rows(SAVED_LOGINS).await.is_empty());
    assert_eq!(
        create(&f, &fresh_id(), &payload).await.0,
        StatusCode::CREATED
    );
}

#[tokio::test]
async fn saved_login_receipt_expiry_even_without_a_record() {
    let f = Fixture::new("saved_login_receipt_expiry").await;
    enable(&f).await;
    let expired = request_id(Utc::now().timestamp_millis() - 24 * 60 * 60 * 1000);
    let payload = login("expired");
    assert_eq!(create(&f, &expired, &payload).await.0, StatusCode::GONE);
    assert!(f.rows(RECEIPTS).await.is_empty());
    assert!(f.rows(SAVED_LOGINS).await.is_empty());
    let future = request_id(Utc::now().timestamp_millis() + 6 * 60 * 1000);
    assert_eq!(
        create(&f, &future, &payload).await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn saved_login_receipt_flag_and_fleet_gate_only_new_claims() {
    let f = Fixture::new("saved_login_receipt_gate").await;
    receipt_indexes::ensure_indexes(&f.state.db).await.unwrap();
    let id = fresh_id();
    let payload = login("gated");
    assert_eq!(
        create(&f, &id, &payload).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    enable(&f).await;
    assert_eq!(create(&f, &id, &payload).await.0, StatusCode::CREATED);
    let replica = security_readiness_service::overlapping_test_replica(&f.state.db).await;
    security_readiness_service::remove_test_replica_capability(&f.state.db, &replica, READINESS)
        .await;
    assert_eq!(
        create(&f, &fresh_id(), &payload).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    set_flag(&f, false).await;
    assert_eq!(create(&f, &id, &payload).await.0, StatusCode::OK);
    assert_eq!(
        create(&f, &fresh_id(), &payload).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(f.rows(RECEIPTS).await.len(), 1);
    assert_eq!(f.rows(SAVED_LOGINS).await.len(), 1);
    assert_eq!(created_intent_count(&f).await, 1);
}

#[tokio::test]
async fn saved_login_receipt_scopes_authority_before_recovery() {
    let f = Fixture::new("saved_login_receipt_authority").await;
    enable(&f).await;
    let id = fresh_id();
    let payload = login("private");
    assert_eq!(create(&f, &id, &payload).await.0, StatusCode::CREATED);
    let other = Uuid::new_v4().to_string();
    f.state
        .db
        .collection::<User>(USERS)
        .insert_one(test_user(&other, UserType::Person))
        .await
        .unwrap();
    let request = json!({"request_id":id,"login":payload});
    let path = format!("{ROUTE}?owner_id={}", f.owner);
    assert_eq!(
        call(&f, &path, &other, "POST", &request).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&f, ROUTE, &other, "POST", &request).await.0,
        StatusCode::CREATED
    );
    assert_eq!(f.rows(RECEIPTS).await.len(), 2);
}

mod lifecycle;
