use super::*;
use crate::crypto::jwt;
use crate::models::{
    api_key::{ApiKey, COLLECTION_NAME as API_KEYS},
    audit_log::{AuditLog, COLLECTION_NAME as AUDIT},
    oauth_client::{COLLECTION_NAME as CLIENTS, OauthClient},
};
use crate::services::key_service::client_keys::tests::Fixture;
use crate::test_utils::test_app_state;
use serde_json::Value;
use uuid::Uuid;

fn headers(f: &Fixture) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let basic =
        base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", f.client.id, f.secret));
    let mut value = header::HeaderValue::from_str(&format!("Basic {basic}")).unwrap();
    value.set_sensitive(true);
    headers.insert(header::AUTHORIZATION, value);
    headers.insert("idempotency-key", "slot".parse().unwrap());
    headers
}

async fn read(response: Response, status: StatusCode) -> Value {
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn request(f: &Fixture, token: &str, attempt: i64) -> CreateRequest {
    CreateRequest {
        token: token.into(),
        name: "Tools".into(),
        scopes: "proxy read".into(),
        attempt,
        allowed_service_ids: vec![f.service.clone()],
        allowed_node_ids: vec![],
        description: None,
        platform: Some("generic".into()),
        rate_limit_per_second: None,
        rate_limit_burst: None,
    }
}

async fn post(state: &AppState, f: &Fixture, input: CreateRequest, status: StatusCode) -> Value {
    read(
        create(State(state.clone()), headers(f), Ok(Json(input))).await,
        status,
    )
    .await
}

fn personal(state: &AppState, f: &Fixture, services: &[String]) -> String {
    jwt::generate_access_token(
        &state.jwt_keys,
        &state.config,
        &Uuid::parse_str(&f.user).unwrap(),
        "openid proxy",
        None,
        None,
        None,
        None,
        Some(jwt::AccessTokenRestrictions {
            resources: &[],
            allowed_service_ids: services,
            allowed_node_ids: &[],
            allow_all_nodes: false,
        }),
    )
    .unwrap()
}

#[tokio::test]
async fn creation_by_another_app_preserves_both_ids_and_shows_secret_once() {
    let f = Fixture::new().await;
    let state = test_app_state(f.db.clone());
    let mut source = f.client.clone();
    source.id = Uuid::new_v4().to_string();
    source.first_party_management = true;
    source.client_key_renewal_enabled = false;
    f.db.collection::<OauthClient>(CLIENTS)
        .insert_one(&source)
        .await
        .unwrap();
    let ids = std::slice::from_ref(&f.service);
    let consent = consent_service::grant_consent_with_services(
        &f.db,
        &f.user,
        &source.id,
        "openid proxy",
        Some(ids.to_vec()),
    )
    .await
    .unwrap();
    let reference = consent_service::protected_reference(&consent).unwrap();
    let token = jwt::generate_oauth_access_token_with_consent(
        &state.jwt_keys,
        &state.config,
        &Uuid::parse_str(&f.user).unwrap(),
        "openid proxy",
        None,
        None,
        None,
        None,
        Some(jwt::AccessTokenRestrictions {
            resources: &[],
            allowed_service_ids: ids,
            allowed_node_ids: &[],
            allow_all_nodes: false,
        }),
        &source.id,
        Some(&reference),
    )
    .unwrap();
    let initial = post(&state, &f, request(&f, &token, 1), StatusCode::CREATED).await;
    let first = initial["key_id"].as_str().unwrap();
    let used = post(&state, &f, request(&f, &token, 1), StatusCode::CONFLICT).await;
    assert_eq!(used["error"], "attempt_used");
    assert!(used.get("key").is_none());
    let answer = post(&state, &f, request(&f, &token, 2), StatusCode::CREATED).await;
    let id = answer["key_id"].as_str().unwrap();
    let keys = f.db.collection::<ApiKey>(API_KEYS);
    assert!(
        !keys
            .find_one(doc! {"_id":first})
            .await
            .unwrap()
            .unwrap()
            .is_active
    );
    let key = keys.find_one(doc! {"_id":id}).await.unwrap().unwrap();
    assert_eq!(key.scopes, "proxy read");
    assert_eq!(key.allowed_service_ids, ids);
    assert!(!key.allow_all_services && !key.allow_auto_connected_services && !key.allow_all_nodes);
    assert_eq!(
        key.expires_at.unwrap() - key.created_at,
        chrono::Duration::days(30)
    );
    assert_eq!(
        key.client_ownership.as_ref().unwrap().client_id,
        f.client.id
    );
    let log =
        f.db.collection::<AuditLog>(AUDIT)
            .find_one(doc! {"event_type":"client_key_created","event_data.key_id":id})
            .await
            .unwrap()
            .unwrap();
    assert!(log.entry_hash.is_some());
    let data = log.event_data.unwrap();
    assert_eq!(data["client_id"], f.client.id);
    assert_eq!(data["token_client_id"], source.id);
    let encoded = data.to_string();
    for private in [
        token.as_str(),
        answer["key"].as_str().unwrap(),
        key.key_hash.as_str(),
        key.client_ownership
            .as_ref()
            .unwrap()
            .idempotency_hash
            .as_str(),
    ] {
        assert!(!encoded.contains(private));
    }
    let auth = AuthUser::personal_key_token(&state, &token).await.unwrap();
    let Json(row) =
        crate::handlers::api_keys::get_key(State(state.clone()), auth, Path(id.to_string()))
            .await
            .unwrap();
    let app = row.created_by_app.unwrap();
    assert_eq!(app.client_id, f.client.id);
    assert_eq!(app.name, f.client.client_name);
    assert_eq!(
        row.renewable_until,
        Some((key.expires_at.unwrap() + keys::WINDOW).to_rfc3339())
    );
    let renewed = read(
        renew(
            State(state.clone()),
            headers(&f),
            Path(id.to_string()),
            Ok(Json(Attempt { attempt: 1 })),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let next = renewed["key_id"].as_str().unwrap().to_string();
    f.db.collection::<OauthClient>(CLIENTS)
        .update_one(
            doc! {"_id":&f.client.id},
            doc! {"$set":{"client_key_renewal_enabled":false}},
        )
        .await
        .unwrap();
    let auth = AuthUser::personal_key_token(&state, &token).await.unwrap();
    let Json(row) =
        crate::handlers::api_keys::get_key(State(state.clone()), auth, Path(next.clone()))
            .await
            .unwrap();
    assert_eq!(
        row.created_by_app.unwrap().predecessor_id.as_deref(),
        Some(id)
    );
    assert!(row.renewable_until.is_none());
    f.db.collection::<OauthClient>(CLIENTS)
        .update_one(
            doc! {"_id":&f.client.id},
            doc! {"$set":{"client_key_renewal_enabled":true}},
        )
        .await
        .unwrap();
    read(
        confirm(State(state.clone()), headers(&f), Path(next.clone())).await,
        StatusCode::OK,
    )
    .await;
    let replay = read(
        renew(
            State(state.clone()),
            headers(&f),
            Path(id.to_string()),
            Ok(Json(Attempt { attempt: 2 })),
        )
        .await,
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(replay["error"], "renewal_confirmed");
    assert_eq!(replay["key_id"], next);
    assert!(replay.get("key").is_none());
    read(
        end(State(state), headers(&f), Path(next)).await,
        StatusCode::OK,
    )
    .await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn creation_requires_every_service_in_token_and_consent() {
    let f = Fixture::new().await;
    let state = test_app_state(f.db.clone());
    let extra = Uuid::new_v4().to_string();
    let ids = [f.service.clone(), extra.clone()];
    let token = personal(&state, &f, &ids);
    let mut input = request(&f, &token, 1);
    input.allowed_service_ids.push(extra.clone());
    let result = post(&state, &f, input, StatusCode::CONFLICT).await;
    assert_eq!(
        result,
        json!({"error":"consent_required","services":[extra]})
    );
    let narrow = personal(&state, &f, &[]);
    let result = post(&state, &f, request(&f, &narrow, 1), StatusCode::CONFLICT).await;
    assert_eq!(
        result,
        json!({"error":"consent_required","services":[f.service]})
    );
    let mut input = request(&f, &token, 1);
    input.allowed_node_ids.push("unlisted".into());
    post(&state, &f, input, StatusCode::BAD_REQUEST).await;
    let mut input = request(&f, &token, 1);
    input.scopes = "proxy write".into();
    post(&state, &f, input, StatusCode::BAD_REQUEST).await;
    assert_eq!(
        f.db.collection::<ApiKey>(API_KEYS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    for scope in ["proxy", "read"] {
        let mut input = request(&f, &token, if scope == "proxy" { 1 } else { 2 });
        input.scopes = scope.into();
        let result = post(&state, &f, input, StatusCode::CREATED).await;
        let key =
            f.db.collection::<ApiKey>(API_KEYS)
                .find_one(doc! {"_id":result["key_id"].as_str().unwrap()})
                .await
                .unwrap()
                .unwrap();
        assert_eq!(key.scopes, scope);
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn delegated_agent_service_account_relay_and_callback_tokens_are_refused_without_key_use() {
    let f = Fixture::new().await;
    let state = test_app_state(f.db.clone());
    let keys = &state.jwt_keys;
    let config = &state.config;
    let user = Uuid::parse_str(&f.user).unwrap();
    let delegated = jwt::generate_delegated_access_token(
        keys,
        config,
        &user,
        "proxy:*",
        &f.client.id,
        120,
        None,
    )
    .unwrap();
    let (service, _) =
        jwt::generate_service_account_token(keys, config, &f.user, "proxy", 120, 0).unwrap();
    let relay = jwt::generate_relay_access_token(
        keys,
        config,
        &user,
        "proxy",
        None,
        &jwt::RelayAgentScope {
            api_key_id: f.old.id.clone(),
            api_key_name: "Tools".into(),
            allowed_service_ids: vec![f.service.clone()],
            allowed_node_ids: vec![],
            allow_all_services: false,
            allow_all_nodes: false,
        },
    )
    .unwrap();
    let callback = jwt::generate_relay_callback_token(
        keys, config, "request", &f.old.id, "message", "generic", "digest",
    )
    .unwrap();
    for token in [&delegated, &f.old.full_key, &service, &relay, &callback] {
        let reply = post(&state, &f, request(&f, token, 1), StatusCode::UNAUTHORIZED).await;
        assert_eq!(reply["error"], "invalid_token");
    }
    let old =
        f.db.collection::<ApiKey>(API_KEYS)
            .find_one(doc! {"_id":&f.old.id})
            .await
            .unwrap()
            .unwrap();
    assert!(old.last_used_at.is_none());
    f.db.drop().await.unwrap();
}

fn router(state: &AppState) -> axum::Router {
    let (public, _) = crate::routes::build_router_with_state(state.clone());
    public.with_state(state.clone())
}

async fn http(
    app: &axum::Router,
    method: &str,
    path: &str,
    headers: HeaderMap,
    data: Value,
) -> Response {
    use tower::ServiceExt;
    let mut request = axum::http::Request::builder().method(method).uri(path);
    *request.headers_mut().unwrap() = headers;
    let request = request
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(data.to_string()))
        .unwrap();
    app.clone().oneshot(request).await.unwrap()
}

fn create_body(f: &Fixture, token: &str, attempt: i64) -> Value {
    json!({"token":token,"attempt":attempt,"name":"Tools","scopes":"proxy read","allowed_service_ids":[f.service]})
}

#[tokio::test]
async fn invalid_client_401_and_authority_failure_503_are_distinct() {
    let f = Fixture::new().await;
    let state = test_app_state(f.db.clone());
    let app = router(&state);
    let response = http(
        &app,
        "DELETE",
        &format!("/oauth/client-keys/{}", f.old.id),
        HeaderMap::new(),
        Value::Null,
    )
    .await;
    assert!(response.headers().contains_key(header::WWW_AUTHENTICATE));
    assert_eq!(
        read(response, StatusCode::UNAUTHORIZED).await,
        json!({"error":"invalid_client"})
    );
    let token = personal(&state, &f, std::slice::from_ref(&f.service));
    let response =
        crate::services::oauth_token_authority_service::with_unavailable_user_read(http(
            &app,
            "POST",
            "/oauth/client-keys",
            headers(&f),
            create_body(&f, &token, 1),
        ))
        .await;
    assert_eq!(
        read(response, StatusCode::SERVICE_UNAVAILABLE).await,
        json!({"error":"temporarily_unavailable"})
    );
    let invalid = http(
        &app,
        "POST",
        "/oauth/client-keys",
        headers(&f),
        create_body(&f, "invalid", 1),
    )
    .await;
    assert_eq!(
        read(invalid, StatusCode::UNAUTHORIZED).await,
        json!({"error":"invalid_token"})
    );
    f.db.drop().await.unwrap();
}

#[test]
fn server_fields_and_all_service_flags_are_not_creation_inputs() {
    for field in [
        "client_ownership",
        "created_by_client_id",
        "allow_all_services",
        "allow_all_nodes",
        "allow_auto_connected_services",
    ] {
        let mut value = json!({"token":"unused","name":"Tools","attempt":1,"scopes":"proxy read","allowed_service_ids":[]});
        value[field] = json!(true);
        assert!(serde_json::from_value::<CreateRequest>(value).is_err());
    }
}

#[tokio::test]
async fn rate_limited_429_shares_the_window_and_returns_retry_after() {
    use crate::services::coordination_service::TEST_RATE_WINDOW_NOW;
    let f = Fixture::new().await;
    let state = test_app_state(f.db.clone());
    TEST_RATE_WINDOW_NOW
        .scope(
            std::cell::Cell::new(mongodb::bson::DateTime::now()),
            async {
                for _ in 0..60 {
                    assert!(
                        limit_client(&state, &f.client.id, "oauth_client_keys")
                            .await
                            .is_ok()
                    );
                }
                let response = http(
                    &router(&state),
                    "DELETE",
                    &format!("/oauth/client-keys/{}", f.old.id),
                    headers(&f),
                    Value::Null,
                )
                .await;
                assert!(response.headers().contains_key(header::RETRY_AFTER));
                assert_eq!(
                    read(response, StatusCode::TOO_MANY_REQUESTS).await,
                    json!({"error":"rate_limited"})
                );
            },
        )
        .await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn renewal_requires_consent_for_switched_off_services_but_not_deleted_ones() {
    use crate::services::api_key_mutation_service;
    use crate::test_utils::test_user_service;

    let f = Fixture::new().await;
    let state = test_app_state(f.db.clone());
    let off = Uuid::new_v4().to_string();
    let removed = Uuid::new_v4().to_string();
    let services = vec![off.clone(), f.service.clone(), removed.clone()];
    let nodes = vec![Uuid::new_v4().to_string()];
    let inventory = f.db.collection::<UserService>(USER_SERVICES);
    inventory
        .insert_many([
            test_user_service(&off, &f.user, "off", "off", None, None),
            test_user_service(&removed, &f.user, "removed", "removed", None, None),
        ])
        .await
        .unwrap();
    api_key_mutation_service::update_one(
        &f.db,
        doc! {"_id": &f.old.id},
        doc! {"$set":{"allowed_service_ids":&services, "allowed_node_ids":&nodes}},
        None,
    )
    .await
    .unwrap();
    inventory
        .update_one(doc! {"_id":&off}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    inventory.delete_one(doc! {"_id":&removed}).await.unwrap();

    // Creation still requires every requested entry, even with full consent.
    consent_service::grant_consent_with_services(
        &f.db,
        &f.user,
        &f.client.id,
        "openid proxy",
        Some(services.clone()),
    )
    .await
    .unwrap();
    let mut input = request(&f, &personal(&state, &f, &services), 1);
    input.allowed_service_ids = services.clone();
    post(&state, &f, input, StatusCode::BAD_REQUEST).await;

    let attempt = || {
        renew(
            State(state.clone()),
            headers(&f),
            Path(f.old.id.clone()),
            Ok(Json(Attempt { attempt: 1 })),
        )
    };
    consent_service::grant_consent_with_services(
        &f.db,
        &f.user,
        &f.client.id,
        "openid proxy",
        Some(vec![]),
    )
    .await
    .unwrap();
    let denied = read(attempt().await, StatusCode::CONFLICT).await;
    assert_eq!(
        denied,
        json!({"error":"consent_required", "services":[off, f.service]})
    );
    consent_service::grant_consent_with_services(
        &f.db,
        &f.user,
        &f.client.id,
        "openid proxy",
        Some(vec![off.clone(), f.service.clone()]),
    )
    .await
    .unwrap();
    let issued = read(attempt().await, StatusCode::CREATED).await;
    let id = issued["key_id"].as_str().unwrap();
    let key =
        f.db.collection::<ApiKey>(API_KEYS)
            .find_one(doc! {"_id":id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(key.allowed_service_ids, services);
    assert_eq!(key.allowed_node_ids, nodes);
    read(
        confirm(State(state.clone()), headers(&f), Path(id.to_owned())).await,
        StatusCode::OK,
    )
    .await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn http_attempt_table_for_creation_and_renewal() {
    let f = Fixture::new().await;
    let state = test_app_state(f.db.clone());
    let app = router(&state);
    let token = personal(&state, &f, std::slice::from_ref(&f.service));
    let renew_path = format!("/oauth/client-keys/{}/renew", f.old.id);
    for path in ["/oauth/client-keys", renew_path.as_str()] {
        let body = |n| {
            if path == renew_path {
                json!({"attempt":n})
            } else {
                create_body(&f, &token, n)
            }
        };
        let send = |h, n| http(&app, "POST", path, h, body(n));
        let mut missing = headers(&f);
        missing.remove("idempotency-key");
        let mut double = headers(&f);
        double.append("idempotency-key", "slot".parse().unwrap());
        for h in [missing, double] {
            assert_eq!(
                read(send(h, 1).await, StatusCode::BAD_REQUEST).await,
                json!({"error":"invalid_request"})
            );
        }
        let first = read(send(headers(&f), 1).await, StatusCode::CREATED).await;
        assert_eq!(
            read(send(headers(&f), 1).await, StatusCode::CONFLICT).await,
            json!({"error":"attempt_used"})
        );
        if path == renew_path {
            let mut other = headers(&f);
            other.insert("idempotency-key", "other".parse().unwrap());
            assert_eq!(
                read(send(other, 2).await, StatusCode::CONFLICT).await,
                json!({"error":"idempotency_key_mismatch"})
            );
        }
        let winner = read(send(headers(&f), 2).await, StatusCode::CREATED).await;
        assert_eq!(winner.as_object().unwrap().len(), 4);
        assert!(winner["key"].as_str().is_some_and(|v| !v.is_empty()));
        assert_eq!(winner["attempt"], 2);
        assert!(DateTime::parse_from_rfc3339(winner["expires_at"].as_str().unwrap()).is_ok());
        let id = winner["key_id"].as_str().unwrap();
        let replaced = format!(
            "/oauth/client-keys/{}/confirm",
            first["key_id"].as_str().unwrap()
        );
        let superseded = json!({"error":"attempt_superseded","last_attempt":2});
        assert_eq!(
            read(
                http(&app, "POST", &replaced, headers(&f), Value::Null).await,
                StatusCode::CONFLICT
            )
            .await,
            superseded
        );
        let key_path = format!("/oauth/client-keys/{id}");
        for _ in 0..2 {
            let response = http(
                &app,
                "POST",
                &format!("{key_path}/confirm"),
                headers(&f),
                Value::Null,
            )
            .await;
            assert_eq!(read(response, StatusCode::OK).await, json!({}));
        }
        let confirmed = json!({"error":"renewal_confirmed","key_id":id,"attempt":2,"expires_at":winner["expires_at"]});
        for (n, expected) in [(1, &superseded), (2, &confirmed), (3, &confirmed)] {
            assert_eq!(
                &read(send(headers(&f), n).await, StatusCode::CONFLICT).await,
                expected
            );
        }
        let ended = read(
            http(&app, "DELETE", &key_path, headers(&f), Value::Null).await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(ended.as_object().unwrap().len(), 1);
        assert!(DateTime::parse_from_rfc3339(ended["ended_at"].as_str().unwrap()).is_ok());
        assert_eq!(
            read(
                http(&app, "DELETE", &key_path, headers(&f), Value::Null).await,
                StatusCode::OK
            )
            .await,
            ended
        );
        for (n, expected) in [
            (1, superseded),
            (2, json!({"error":"key_ended"})),
            (3, json!({"error":"key_ended"})),
        ] {
            assert_eq!(
                read(send(headers(&f), n).await, StatusCode::CONFLICT).await,
                expected
            );
        }
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn regrant_allows_a_fresh_creation_without_reopening_the_withdrawn_slot() {
    for app_later in [false, true] {
        let f = Fixture::new().await;
        let state = test_app_state(f.db.clone());
        let app = router(&state);
        let path = "/oauth/client-keys";
        let token = personal(&state, &f, std::slice::from_ref(&f.service));
        let send = |h, n| http(&app, "POST", path, h, create_body(&f, &token, n));
        let old = read(send(headers(&f), 1).await, StatusCode::CREATED).await;
        let old_id = old["key_id"].as_str().unwrap();
        let pair = mongodb::bson::DateTime::from_chrono(Utc::now() + chrono::Duration::days(1));
        crate::services::api_key_mutation_service::update_one(
            &f.db,
            doc! {"_id":old_id},
            doc! {"$set":{"created_at":pair}},
            None,
        )
        .await
        .unwrap();
        consent_service::revoke_consent(&f.db, &f.user, &f.client.id)
            .await
            .unwrap();
        consent_service::grant_consent_with_services(
            &f.db,
            &f.user,
            &f.client.id,
            "openid proxy",
            Some(vec![f.service.clone()]),
        )
        .await
        .unwrap();
        assert_eq!(
            read(send(headers(&f), 2).await, StatusCode::CONFLICT).await,
            json!({"error":"key_ended"})
        );
        let app_cutoff = mongodb::bson::DateTime::from_chrono(
            pair.to_chrono() + chrono::Duration::hours(if app_later { 1 } else { -1 }),
        );
        f.db.collection::<OauthClient>(CLIENTS)
            .update_one(
                doc! {"_id":&f.client.id},
                doc! {"$set":{"client_keys_revoked_at":app_cutoff}},
            )
            .await
            .unwrap();
        let mut fresh = headers(&f);
        fresh.insert("idempotency-key", "fresh".parse().unwrap());
        let new = read(send(fresh, 1).await, StatusCode::CREATED).await;
        let id = new["key_id"].as_str().unwrap();
        let key = f.row(id).await;
        assert_eq!(
            key.created_at,
            pair.max(app_cutoff).to_chrono() + chrono::Duration::milliseconds(1)
        );
        assert!(key.issued_at() < pair.to_chrono());
        assert_eq!(key.updated_at, Some(key.issued_at()));
        assert_eq!(
            key.expires_at,
            Some(key.issued_at() + chrono::Duration::days(30))
        );

        let source_time = if app_later {
            let later =
                mongodb::bson::DateTime::from_chrono(key.created_at + chrono::Duration::hours(1));
            crate::services::api_key_mutation_service::update_one(
                &f.db,
                doc! {"_id":id},
                doc! {"$set":{"created_at":later}},
                None,
            )
            .await
            .unwrap();
            later.to_chrono()
        } else {
            key.created_at
        };
        let renew = format!("/oauth/client-keys/{id}/renew");
        let next = read(
            http(&app, "POST", &renew, headers(&f), json!({"attempt":1})).await,
            StatusCode::CREATED,
        )
        .await;
        let successor = f.row(next["key_id"].as_str().unwrap()).await;
        assert_eq!(successor.created_at, source_time);
        assert_eq!(successor.updated_at, Some(successor.issued_at()));
        assert_eq!(
            successor.expires_at,
            Some(successor.issued_at() + chrono::Duration::days(30))
        );
        assert_eq!(
            f.row(id).await.client_ownership.unwrap().confirmed_at,
            Some(successor.issued_at())
        );
        for cleanup in [false, true] {
            if cleanup {
                keys::clean_withdrawn(&f.db, &mut String::new())
                    .await
                    .unwrap();
            }
            use crate::services::key_service::validate_api_key;
            assert_eq!(f.row(old_id).await.is_active, !cleanup);
            assert!(
                validate_api_key(&f.db, old["key"].as_str().unwrap())
                    .await
                    .is_err()
            );
            validate_api_key(&f.db, new["key"].as_str().unwrap())
                .await
                .unwrap();
            validate_api_key(&f.db, next["key"].as_str().unwrap())
                .await
                .unwrap();
            let confirmed = f
                .row(&successor.id)
                .await
                .client_ownership
                .unwrap()
                .confirmed_at
                .unwrap();
            assert!(confirmed < pair.to_chrono());
            assert_eq!(
                f.row(id).await.expires_at,
                Some(confirmed + chrono::Duration::minutes(10))
            );
        }
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn http_renewal_refusal_table() {
    let f = Fixture::new().await;
    let app = router(&test_app_state(f.db.clone()));
    let path = format!("/oauth/client-keys/{}/renew", f.old.id);
    // Each row changes the previous state. No refusal can consume attempt 1.
    for (case, status, expected) in [
        (
            "unknown",
            StatusCode::NOT_FOUND,
            json!({"error":"key_not_found"}),
        ),
        (
            "old",
            StatusCode::GONE,
            json!({"error":"renewal_window_over"}),
        ),
        (
            "narrow",
            StatusCode::CONFLICT,
            json!({"error":"consent_required","services":[f.service]}),
        ),
        (
            "inactive",
            StatusCode::CONFLICT,
            json!({"error":"account_inactive"}),
        ),
        ("ended", StatusCode::CONFLICT, json!({"error":"key_ended"})),
        (
            "off",
            StatusCode::FORBIDDEN,
            json!({"error":"renewal_not_allowed"}),
        ),
    ] {
        let mut target = path.as_str();
        match case {
            "unknown" => target = "/oauth/client-keys/unknown/renew",
            "old" => f.expire(91).await,
            "narrow" => {
                consent_service::grant_consent_with_services(
                    &f.db,
                    &f.user,
                    &f.client.id,
                    "openid proxy",
                    Some(vec![]),
                )
                .await
                .unwrap();
            }
            "inactive" => {
                f.db.collection::<User>(USERS)
                    .update_one(doc! {"_id":&f.user}, doc! {"$set":{"is_active":false}})
                    .await
                    .unwrap();
            }
            "ended" => {
                let response = http(
                    &app,
                    "DELETE",
                    &format!("/oauth/client-keys/{}", f.old.id),
                    headers(&f),
                    Value::Null,
                )
                .await;
                read(response, StatusCode::OK).await;
            }
            "off" => {
                f.db.collection::<OauthClient>(CLIENTS)
                    .update_one(
                        doc! {"_id":&f.client.id},
                        doc! {"$set":{"client_key_renewal_enabled":false}},
                    )
                    .await
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let response = http(&app, "POST", target, headers(&f), json!({"attempt":1})).await;
        assert_eq!(read(response, status).await, expected);
    }
    f.db.drop().await.unwrap();
}
