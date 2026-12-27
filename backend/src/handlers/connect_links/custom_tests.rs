use super::*;
use crate::{
    models::{
        connect_link::{COLLECTION_NAME as LINKS, ConnectLink},
        org_membership::{MemberScopeSource, OrgRole},
        user::{COLLECTION_NAME as USERS, User, UserType},
        user_api_key::COLLECTION_NAME as CREDENTIALS,
        user_endpoint::COLLECTION_NAME as ENDPOINTS,
        user_service::COLLECTION_NAME as SERVICES,
    },
    services::{key_service, org_service},
    test_utils::{connect_transaction_test_database, test_app_state, test_auth_user, test_user},
};
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use base64::Engine;
use mongodb::{
    IndexModel,
    bson::{self, Document, doc},
    options::IndexOptions,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const URL: &str = "https://93.184.216.34/v1";

fn request() -> Value {
    json!({"custom":{"name":"Orders","endpoint_url":URL,"auth_method":"header","auth_key_name":"X-Orders"}})
}

/// Decodes like the route's JSON extractor, then calls the handler.
async fn create_hosted_link(
    state: State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    value: Value,
) -> AppResult<Json<CreateConnectLinkResponse>> {
    let request = serde_json::from_value(value)
        .map_err(|_| AppError::ValidationError("Invalid connection request".into()))?;
    super::create_hosted_link(state, auth, headers, Json(request)).await
}

async fn fixture() -> (AppState, String) {
    let db = connect_transaction_test_database("custom_connect").await;
    let id = Uuid::new_v4().to_string();
    db.collection::<User>(USERS)
        .insert_one(test_user(&id, UserType::Person))
        .await
        .unwrap();
    db.collection::<ConnectLink>(LINKS)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"token_hash":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await
        .unwrap();
    (test_app_state(db), id)
}

async fn call(
    state: &AppState,
    bearer: &str,
    method: &str,
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    let (_, router) = crate::routes::build_router_with_state(state.clone());
    let response = router
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(format!("/api/v1/{path}"))
                .extension(ConnectInfo("127.0.0.1:4356".parse::<SocketAddr>().unwrap()))
                .header("authorization", format!("Bearer {bearer}"))
                .header("content-type", "application/json")
                .header("idempotency-key", "first-attempt")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn check_rows(state: &AppState, owner: &str, count: u64) {
    for collection in [ENDPOINTS, CREDENTIALS, SERVICES] {
        let rows = state.db.collection::<Document>(collection);
        assert_eq!(
            rows.count_documents(doc! {}).await.unwrap(),
            count,
            "{collection}"
        );
        assert_eq!(
            rows.count_documents(doc! {"user_id":owner}).await.unwrap(),
            count,
            "{collection}"
        );
    }
}

fn token(response: &Value) -> &str {
    response["connect_url"]
        .as_str()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
}

#[tokio::test]
async fn restricted_agent_retries_and_polls_without_gaining_access() {
    let (state, owner) = fixture().await;
    let restricted_key = |scope| {
        key_service::create_api_key(
            &state.db,
            &owner,
            "Requester",
            scope,
            None,
            None,
            Some(&[]),
            None,
            Some(false),
            Some(false),
            Some(false),
            None,
            None,
            Some("codex"),
            None,
        )
    };
    let proxy = restricted_key("proxy").await.unwrap();
    assert_eq!(
        call(&state, &proxy.full_key, "POST", "connect-links", request())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let key = restricted_key("proxy write").await.unwrap();
    let create = || call(&state, &key.full_key, "POST", "connect-links", request());
    let ((status, created), (retry_status, retried)) = tokio::join!(create(), create());
    assert_eq!(status, StatusCode::OK);
    assert_eq!(retry_status, StatusCode::OK);
    assert!(created == retried);
    let mut mismatch = request();
    mismatch["custom"]["name"] = json!("Other");
    assert_eq!(
        call(&state, &key.full_key, "POST", "connect-links", mismatch)
            .await
            .0,
        StatusCode::CONFLICT
    );
    let raw = token(&created);
    let stored = state
        .db
        .collection::<ConnectLink>(LINKS)
        .find_one(doc! {})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.id, created["id"]);
    assert_eq!(stored.service_id, format!("custom:{}", stored.id));
    assert_eq!(stored.service_slug, stored.service_id);
    // The old reader requires precisely 64 hex characters after nyx_clk_.
    let legacy = raw.strip_prefix("nyx_clk_").unwrap();
    assert!(!(legacy.len() == 64 && legacy.bytes().all(|b| b.is_ascii_hexdigit())));
    assert!(!format!("{stored:?}").contains(URL));
    assert!(
        !bson::to_document(&stored)
            .unwrap()
            .to_string()
            .contains(raw)
    );
    let Json(preview) = preview_connect_link(
        State(state.clone()),
        Ok(crate::mw::auth::OptionalAuthUser(None)),
        ConnectInfo("127.0.0.1:4356".parse().unwrap()),
        HeaderMap::new(),
        Json(PreviewConnectLinkRequest { token: raw.into() }),
    )
    .await
    .unwrap();
    assert_eq!(preview.connect_method, "custom");
    assert_eq!(preview.service_name, "Orders");
    assert_eq!(preview.auth_method.as_deref(), Some("header"));
    assert_eq!(preview.auth_key_name, "X-Orders");
    assert_eq!(preview.endpoint_url.as_deref(), Some(URL));
    assert_eq!(preview.requested_by.as_deref(), Some("Requester"));
    let completion = json!({"token":raw,"credential":"private-value","name":"Work"});
    assert_eq!(
        call(
            &state,
            &key.full_key,
            "POST",
            "connect-links/complete",
            completion.clone()
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let complete = || {
        complete_connect_link(
            State(state.clone()),
            test_auth_user(&owner),
            ConnectInfo("127.0.0.1:4356".parse().unwrap()),
            HeaderMap::new(),
            Json(serde_json::from_value(completion.clone()).unwrap()),
        )
    };
    let (a, b) = tokio::join!(complete(), complete());
    assert_ne!(a.is_ok(), b.is_ok());
    check_rows(&state, &owner, 1).await;
    let service = state
        .db
        .collection::<Document>(SERVICES)
        .find_one(doc! {})
        .await
        .unwrap()
        .unwrap();
    let id = service.get_str("_id").unwrap();
    assert_eq!(service.get_str("auth_key_name").unwrap(), "X-Orders");
    assert_eq!(service.get_str("slug").unwrap(), "work");
    assert_eq!(
        state
            .db
            .collection::<Document>(ENDPOINTS)
            .count_documents(doc! {"label":"Work","url":URL})
            .await
            .unwrap(),
        1
    );
    let (status, poll) = call(
        &state,
        &key.full_key,
        "GET",
        &format!("connect-links/{}", stored.id),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(poll["connected_service"]["id"], id);
    assert_eq!(poll["connected_service"]["slug"], "work");
    assert!(!poll.to_string().contains("private-value"));
    assert_eq!(
        call(
            &state,
            &key.full_key,
            "GET",
            &format!("keys/{id}"),
            Value::Null
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert!(create().await.1 == created);
    assert_eq!(
        state
            .db
            .collection::<ConnectLink>(LINKS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn delegated_relay_and_service_accounts_cannot_create_custom_links() {
    let (state, _) = fixture().await;
    for claim in ["delegated", "relay", "sa"] {
        let payload = json!({(claim):true, "scope":"account:read"});
        let bearer = format!(
            "header.{}.signature",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.to_string())
        );
        assert_eq!(
            call(&state, &bearer, "POST", "connect-links", request())
                .await
                .0,
            StatusCode::FORBIDDEN,
            "{claim}"
        );
    }
    assert_eq!(
        state
            .db
            .collection::<ConnectLink>(LINKS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn custom_org_completion_requires_admin_and_keeps_owner() {
    let (state, admin) = fixture().await;
    let org = org_service::create_org_user(&state.db, "Orders", None, None)
        .await
        .unwrap();
    org_service::create_membership(
        &state.db,
        &org.id,
        &admin,
        OrgRole::Admin,
        MemberScopeSource::Inherit,
        None,
    )
    .await
    .unwrap();
    let mut agent = test_auth_user(&org.id);
    agent.auth_method = crate::mw::auth::AuthMethod::ApiKey;
    agent.api_key_id = Some(Uuid::new_v4().to_string());
    let Json(created) =
        create_hosted_link(State(state.clone()), agent, HeaderMap::new(), request())
            .await
            .unwrap();
    let raw = created.connect_url.rsplit('/').next().unwrap();
    let complete = |actor, endpoint_url| {
        connect_link_service::complete(
            &state.db,
            &state.encryption_keys,
            actor,
            raw,
            connect_link_service::CompleteInput {
                endpoint_url,
                credential: Some("private-value"),
                ..Default::default()
            },
            false,
        )
    };
    let outsider = Uuid::new_v4().to_string();
    assert!(complete(&outsider, None).await.is_err());
    assert!(
        complete(&admin, Some("https://93.184.216.34/other"))
            .await
            .is_err()
    );
    check_rows(&state, &org.id, 0).await;
    complete(&admin, None).await.unwrap();
    check_rows(&state, &org.id, 1).await;
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn invalid_custom_requests_leave_no_resources() {
    let (state, owner) = fixture().await;
    for url in [
        "relative",
        "ssh://orders",
        "http://169.254.169.254",
        "https://u:p@93.184.216.34",
        "https://93.184.216.34?key=1",
        "https://93.184.216.34/#fragment",
    ] {
        let mut body = request();
        body["custom"]["endpoint_url"] = json!(url);
        assert!(matches!(
            create_hosted_link(
                State(state.clone()),
                test_auth_user(&owner),
                HeaderMap::new(),
                body
            )
            .await,
            Err(AppError::ValidationError(_) | AppError::BadRequest(_) | AppError::Forbidden(_))
        ));
    }
    for value in [
        json!({}),
        json!({"service_slug":"github","custom":request()["custom"]}),
        json!({"custom":request()["custom"],"node_id":"node"}),
        json!({"custom":{"name":"Orders","endpoint_url":URL,"auth_method":"query"}}),
        json!({"custom":{"name":"Orders","endpoint_url":URL,"auth_method":"unknown"}}),
    ] {
        assert!(
            create_hosted_link(
                State(state.clone()),
                test_auth_user(&Uuid::new_v4().to_string()),
                HeaderMap::new(),
                value
            )
            .await
            .is_err()
        );
    }
    assert_eq!(
        state
            .db
            .collection::<ConnectLink>(LINKS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn terminal_links_leave_no_resources() {
    let (state, owner) = fixture().await;
    for mode in ["decline", "cancel", "expire"] {
        let Json(created) = create_hosted_link(
            State(state.clone()),
            test_auth_user(&owner),
            HeaderMap::new(),
            request(),
        )
        .await
        .unwrap();
        let raw = created.connect_url.rsplit('/').next().unwrap();
        match mode {
            "decline" => {
                connect_link_service::cancel_by_token(&state.db, &owner, raw)
                    .await
                    .unwrap();
            }
            "cancel" => {
                connect_link_service::cancel(&state.db, &owner, &created.id)
                    .await
                    .unwrap();
            }
            _ => {
                state
                    .db
                    .collection::<ConnectLink>(LINKS)
                    .update_one(
                        doc! {"_id":&created.id},
                        doc! {"$set":{"expires_at":bson::DateTime::from_millis(0)}},
                    )
                    .await
                    .unwrap();
            }
        }
        assert!(
            connect_link_service::complete(
                &state.db,
                &state.encryption_keys,
                &owner,
                raw,
                connect_link_service::CompleteInput {
                    credential: Some("private-value"),
                    ..Default::default()
                },
                false
            )
            .await
            .is_err()
        );
        check_rows(&state, &owner, 0).await;
    }
    state.db.drop().await.unwrap();
}
