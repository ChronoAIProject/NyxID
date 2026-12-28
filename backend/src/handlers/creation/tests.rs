use super::*;
use crate::{
    errors::CreationConflict,
    models::{
        api_creation_receipt::COLLECTION_NAME as RECEIPTS,
        org_membership::{COLLECTION_NAME as MEMBERS, OrgRole},
        user::{COLLECTION_NAME as USERS, User, UserType},
    },
    services::idempotency_service::{begin, ensure_indexes},
    test_utils::{
        connect_transaction_test_database, test_app_state, test_auth_user, test_membership,
        test_user,
    },
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request as HttpRequest, StatusCode},
};
use bson::{Document, doc};
use futures::TryStreamExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Fixture {
    app: Router,
    state: AppState,
    actor: String,
}

impl Fixture {
    async fn new() -> Self {
        let db = connect_transaction_test_database("api_create").await;
        ensure_indexes(&db).await.unwrap();
        let actor = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&actor, UserType::Person))
            .await
            .unwrap();
        let state = test_app_state(db);
        let app = crate::routes::build_router_with_state(state.clone())
            .1
            .with_state(state.clone());
        Self { app, state, actor }
    }

    async fn post(&self, path: &str, keys: &[&str], body: &Value) -> (StatusCode, Value) {
        // Fresh credentials for each retry.
        let token = crate::crypto::jwt::generate_access_token(
            &self.state.jwt_keys,
            &self.state.config,
            &Uuid::parse_str(&self.actor).unwrap(),
            "",
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let mut req = HttpRequest::post(path)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json");
        for key in keys {
            req = req.header("Idempotency-Key", *key);
        }
        let response = self
            .app
            .clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn count(&self, name: &str) -> u64 {
        self.state
            .db
            .collection::<Document>(name)
            .count_documents(doc! {})
            .await
            .unwrap()
    }
}

fn completed(body: &Value, id: &str, unavailable: bool) {
    assert_eq!(body["error"], "conflict");
    assert_eq!(body["error_code"], 1004);
    assert!(
        body["details"]
            == json!({"reason":"idempotency_completed","resource_id":id,"secret_unavailable":unavailable})
    );
}

#[tokio::test]
async fn lost_answers_identify_original_resources_without_reissuing_secrets() {
    let f = Fixture::new().await;
    let key = Uuid::new_v4().to_string();
    let private = Uuid::new_v4().to_string();
    for (path, request, pointer, secret, collection) in [
        (
            "/api/v1/api-keys",
            json!({"name":"review-agent"}),
            "/id",
            Some("full_key"),
            crate::models::api_key::COLLECTION_NAME,
        ),
        (
            "/api/v1/keys",
            json!({"label":"Review","slug":"review","credential":private,"endpoint_url":"https://127.0.0.1","auth_method":"bearer"}),
            "/id",
            None,
            crate::models::user_service::COLLECTION_NAME,
        ),
        (
            "/api/v1/triggers",
            json!({"label":"Review","delivery":{"type":"notification"}}),
            "/trigger/id",
            Some("secret"),
            crate::models::trigger::COLLECTION_NAME,
        ),
        (
            "/api/v1/nodes/register-token",
            json!({"name":"review-node"}),
            "/token_id",
            Some("token"),
            crate::models::node_registration_token::COLLECTION_NAME,
        ),
    ] {
        let (status, first) = f.post(path, &[&key], &request).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        let id = first.pointer(pointer).unwrap().as_str().unwrap();
        let (status, retry) = f.post(path, &[&key], &request).await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}");
        crate::api_docs::contract_tests::check_json(path, "post", "409", &retry);
        completed(&retry, id, secret.is_some());
        assert_eq!(f.count(collection).await, 1);
        let receipt = f
            .state
            .db
            .collection::<Document>(RECEIPTS)
            .find_one(doc! {"resource_id":id})
            .await
            .unwrap()
            .unwrap();
        let ttl = receipt.get_datetime("expires_at").unwrap().to_chrono() - chrono::Utc::now();
        assert!((1438..=1440).contains(&ttl.num_minutes()));
        let evidence = format!("{receipt:?}{retry}");
        assert!(!evidence.contains(&key) && !evidence.contains(&private));
        if let Some(field) = secret {
            let value = first[field].as_str().unwrap();
            assert!(!value.is_empty() && !evidence.contains(value));
        }
        let mut changed = request.clone();
        let field = if changed.get("name").is_some() {
            "name"
        } else if changed.get("credential").is_some() {
            "credential"
        } else {
            "label"
        };
        changed[field] = json!("another-value");
        let (status, conflict) = f.post(path, &[&key], &changed).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            conflict["details"],
            json!({"reason":"idempotency_mismatch"})
        );
        assert_eq!(f.count(collection).await, 1);
    }
    assert_eq!(f.count(RECEIPTS).await, 4);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn simultaneous_posts_grant_only_one_registration_and_unkeyed_posts_stay_independent() {
    let f = Fixture::new().await;
    let path = "/api/v1/nodes/register-token";
    let body = json!({"name":"one-node"});
    let keys = ["one-request"];
    let (a, b) = tokio::join!(f.post(path, &keys, &body), f.post(path, &keys, &body));
    let (first, other) = if a.0 == StatusCode::OK {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(first.0, StatusCode::OK);
    assert_eq!(other.0, StatusCode::CONFLICT);
    assert!(matches!(
        other.1["details"]["reason"].as_str(),
        Some("idempotency_unsettled" | "idempotency_completed")
    ));
    let (status, retry) = f.post(path, &keys, &body).await;
    assert_eq!(status, StatusCode::CONFLICT);
    completed(&retry, first.1["token_id"].as_str().unwrap(), true);
    for _ in 0..2 {
        assert_eq!(f.post(path, &[], &body).await.0, StatusCode::OK);
    }
    assert_eq!(
        f.count(crate::models::node_registration_token::COLLECTION_NAME)
            .await,
        3
    );
    assert_eq!(f.count(RECEIPTS).await, 1);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn invalid_or_repeated_header_never_claims_or_creates() {
    let f = Fixture::new().await;
    let path = "/api/v1/api-keys";
    let body = json!({"name":"example"});
    let oversized = "k".repeat(129);
    for keys in [
        &[""][..],
        &["space here"],
        &["same", "same"],
        &["a", "b"],
        &[&oversized],
    ] {
        let (status, value) = f.post(path, keys, &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value["error"], "validation_error");
    }
    assert_eq!(f.count(RECEIPTS).await, 0);
    assert_eq!(f.count(crate::models::api_key::COLLECTION_NAME).await, 0);
    let (status, first) = f.post(path, &[&"k".repeat(128)], &body).await;
    assert_eq!(status, StatusCode::OK);
    let (status, retry) = f
        .post(
            path,
            &[&"k".repeat(128)],
            &json!({"never_expires":false,"name":"example"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    completed(&retry, first["id"].as_str().unwrap(), true);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn organization_receipt_rechecks_access_and_is_separate_from_personal_creation() {
    let f = Fixture::new().await;
    let db = &f.state.db;
    let org = Uuid::new_v4().to_string();
    db.collection::<User>(USERS)
        .insert_one(test_user(&org, UserType::Org))
        .await
        .unwrap();
    let membership = test_membership(&org, &f.actor, OrgRole::Admin, None);
    let members = db.collection::<crate::models::org_membership::OrgMembership>(MEMBERS);
    members.insert_one(&membership).await.unwrap();
    let path = "/api/v1/nodes/register-token";
    let body = json!({"name":"org-node","owner_user_id":org});
    let key = ["same-request"];
    let (status, first) = f.post(path, &key, &body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        f.post(path, &key, &json!({"name":"org-node"})).await.0,
        StatusCode::OK
    );
    members
        .delete_one(doc! {"_id":&membership.id})
        .await
        .unwrap();
    let (status, retry) = f.post(path, &key, &body).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        !retry
            .to_string()
            .contains(first["token_id"].as_str().unwrap())
    );
    assert_eq!(f.count(RECEIPTS).await, 2);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn lost_completion_stays_closed_across_callers_and_replica_handles() {
    let f = Fixture::new().await;
    let db = &f.state.db;
    let indexes: Vec<_> = db
        .collection::<Document>(RECEIPTS)
        .list_indexes()
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert!(indexes.iter().any(|i| i.keys == doc! {"expires_at":1}
        && i.options.as_ref().unwrap().expire_after == Some(std::time::Duration::ZERO)));
    assert!(
        indexes
            .iter()
            .any(|i| i.keys == doc! {"user_id":1,"actor_user_id":1,"scope":1}
                && i.options.as_ref().unwrap().unique == Some(true))
    );
    let auth = test_auth_user(&f.actor);
    let request = || {
        Some(
            Attempt::new(
                b"retry",
                &json!({"label":"one"}),
                f.state.cli_pairing_hmac_key.as_slice(),
            )
            .unwrap(),
        )
    };
    let claim = begin(db, "triggers", &auth, &f.actor, request())
        .await
        .unwrap()
        .unwrap();
    drop(claim);
    let other = db.client().database(db.name());
    let error = begin(&other, "triggers", &auth, &f.actor, request())
        .await
        .err()
        .unwrap();
    assert!(matches!(
        error,
        AppError::CreationConflict(CreationConflict::Unsettled)
    ));
    assert!(!format!("{error:?}").contains("retry"));
    let mut app = auth.clone();
    app.oauth_client_id = Some(Uuid::new_v4().to_string());
    let mut agent = auth.clone();
    agent.api_key_id = Some(Uuid::new_v4().to_string());
    for caller in [&app, &agent] {
        assert!(
            begin(db, "triggers", caller, &f.actor, request())
                .await
                .unwrap()
                .is_some()
        );
    }
    assert_eq!(f.count(RECEIPTS).await, 3);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn specialist_retry_identifies_one_agent_and_refuses_changed_inputs() {
    let f = Fixture::new().await;
    let db = &f.state.db;
    crate::services::assistant_nyxagent::ensure_indexes(db)
        .await
        .unwrap();
    let path = "/api/v1/assistant/nyxagent/agents";
    let key = ["specialist-request"];
    let body = json!({"name":"editor","description":"Review drafts"});
    let (status, first) = f.post(path, &key, &body).await;
    assert_eq!(status, StatusCode::CREATED);
    let id = first["id"].as_str().unwrap();
    let mut retry = body.clone();
    retry["services"] = json!([]);
    let (status, replay) = f.post(path, &key, &retry).await;
    assert_eq!(status, StatusCode::CONFLICT);
    completed(&replay, id, false);
    retry["name"] = json!("author");
    let (status, mismatch) = f.post(path, &key, &retry).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(mismatch["details"]["reason"], "idempotency_mismatch");
    assert_eq!(f.count(RECEIPTS).await, 1);
    assert_eq!(f.post(path, &[], &retry).await.0, StatusCode::CREATED);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn specialist_receipts_keep_member_creation_and_check_live_authority() {
    let f = Fixture::new().await;
    let db = &f.state.db;
    crate::services::assistant_nyxagent::ensure_indexes(db)
        .await
        .unwrap();
    use crate::services::{feature_flag_service as flags, security_readiness_service};
    let ready = security_readiness_service::controlled_ready_test_replica(db).await;
    flags::set_platform_override(
        db,
        "assistant:org-agents",
        &flags::FlagTarget::Global,
        true,
        &f.actor,
    )
    .await
    .unwrap();
    let org = Uuid::new_v4().to_string();
    db.collection::<User>(USERS)
        .insert_one(test_user(&org, UserType::Org))
        .await
        .unwrap();
    let members = db.collection::<crate::models::org_membership::OrgMembership>(MEMBERS);
    let membership = test_membership(&org, &f.actor, OrgRole::Member, None);
    members.insert_one(&membership).await.unwrap();
    let path = "/api/v1/assistant/nyxagent/agents";
    let key = ["org-specialist"];
    let body = json!({"org":org,"name":"editor","description":"Review drafts"});
    let (status, first) = f.post(path, &key, &body).await;
    assert_eq!(status, StatusCode::CREATED);
    let id = first["id"].as_str().unwrap();
    completed(&f.post(path, &key, &body).await.1, id, false);
    members
        .delete_one(doc! {"_id":&membership.id})
        .await
        .unwrap();
    let (status, rejected) = f.post(path, &key, &body).await;
    assert!(matches!(
        status,
        StatusCode::NOT_FOUND | StatusCode::FORBIDDEN
    ));
    assert!(!rejected.to_string().contains(id));
    ready.abort();
    db.drop().await.unwrap();
}
