use super::*;
use crate::services::billing::route_inventory::{
    BillingIngress, BillingRoutePolicy, enforce_billing_egress_classification,
};
use crate::services::credential_record_service as records;
use crate::test_utils::{test_app_state, test_auth_user, test_user};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{HeaderMap, Request, StatusCode},
    routing::any,
};

struct Fixture {
    state: crate::AppState,
    owner: String,
    provider_id: String,
    catalog: DownstreamService,
    connection: UserService,
    server: tokio::task::JoinHandle<()>,
    requests: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn fixture() -> Fixture {
    provider_fixture("openai", None).await
}

async fn provider_fixture(slug: &str, upstream: Option<String>) -> Fixture {
    let db = connect_test_database("optional_transport").await.unwrap();
    let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = requests.clone();
    let app = Router::new().route(
        "/{*path}",
        any(move |headers: HeaderMap| {
            observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async move {
                axum::Json(serde_json::json!({
                    "github": headers.get("X-GitHub-Token").map(|v| v.to_str().unwrap()),
                    "authorization": headers.get("Authorization").map(|v| v.to_str().unwrap()),
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let owner = uuid::Uuid::new_v4().to_string();
    db.collection(crate::models::user::COLLECTION_NAME)
        .insert_one(test_user(&owner, crate::models::user::UserType::Person))
        .await
        .unwrap();
    let mut llm_provider = multi_conn_provider("api_key");
    llm_provider.slug = slug.into();
    let mut provider = multi_conn_provider("oauth2");
    provider.slug = "github".into();
    db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
        .insert_many([&llm_provider, &provider])
        .await
        .unwrap();
    let mut catalog = no_auth_catalog();
    catalog.slug = format!("llm-{slug}");
    catalog.base_url = upstream.unwrap_or(base_url);
    catalog.provider_config_id = Some(llm_provider.id);
    catalog.identity_propagation_mode = "none".into();
    catalog.inject_delegation_token = false;
    db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .insert_one(&catalog)
        .await
        .unwrap();
    // Catalog-backed MCP connections publish registered template operations.
    // Exercise discovery of a real operation rather than the custom-service
    // generic proxy fallback.
    db.collection::<mongodb::bson::Document>(crate::models::service_endpoint::COLLECTION_NAME)
        .insert_one(doc! {
            "_id": uuid::Uuid::new_v4().to_string(),
            "service_id": &catalog.id,
            "name": "probe",
            "method": "GET",
            "path": "/probe",
            "is_active": true,
            "created_at": mongodb::bson::DateTime::now(),
            "updated_at": mongodb::bson::DateTime::now(),
        })
        .await
        .unwrap();
    let mut requirement = sample_spr("header", Some("X-GitHub-Token"));
    requirement.id = uuid::Uuid::new_v4().to_string();
    requirement.service_id = catalog.id.clone();
    requirement.provider_config_id = provider.id.clone();
    requirement.required = false;
    db.collection::<ServiceProviderRequirement>(REQUIREMENTS)
        .insert_one(requirement)
        .await
        .unwrap();
    let state = test_app_state(db.clone());
    // Exercise the listing side effect that switches execution from legacy
    // catalog resolution to the automatic UserService route.
    let listed = Box::pin(crate::handlers::keys::list_keys(
        State(state.clone()),
        test_auth_user(&owner),
    ))
    .await
    .unwrap();
    let connection = automatic_service(&db, &owner, &catalog.id).await;
    assert!(listed.0.keys.iter().any(|key| key.id == connection.id));
    Fixture {
        state,
        owner,
        provider_id: provider.id,
        catalog,
        connection,
        server,
        requests,
    }
}

async fn token_for(f: &Fixture, owner: &str, value: &str) -> String {
    let id = insert_provider_token(&f.state.db, owner, &f.provider_id).await;
    let tokens = f
        .state
        .db
        .collection::<UserProviderToken>(USER_PROVIDER_TOKENS);
    let mut token = tokens.find_one(doc! { "_id": &id }).await.unwrap().unwrap();
    let (versions, access, refresh) =
        records::oauth_token_fields(&f.state.encryption_keys, &id, owner, None, value, None)
            .await
            .unwrap();
    token.secret_context_versions = versions;
    token.access_token_encrypted = Some(access);
    token.refresh_token_encrypted = refresh;
    tokens
        .replace_one(doc! { "_id": &id }, token)
        .await
        .unwrap();
    id
}

async fn rest_echo(f: &Fixture) -> serde_json::Value {
    rest_echo_at(f, false).await
}

async fn rest_echo_at(f: &Fixture, by_slug: bool) -> serde_json::Value {
    let mut request = Request::builder()
        .uri(if by_slug {
            format!("/api/v1/proxy/s/{}/probe", f.connection.slug)
        } else {
            format!("/api/v1/proxy/{}/probe", f.catalog.id)
        })
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(BillingRoutePolicy::Metered(BillingIngress::Proxy));
    let response = if by_slug {
        Box::pin(crate::handlers::proxy::proxy_request_by_slug(
            State(f.state.clone()),
            test_auth_user(&f.owner),
            Default::default(),
            Path((f.connection.slug.clone(), "probe".into())),
            request,
        ))
        .await
    } else {
        Box::pin(crate::handlers::proxy::proxy_request(
            State(f.state.clone()),
            test_auth_user(&f.owner),
            Default::default(),
            Path((f.catalog.id.clone(), "probe".into())),
            request,
        ))
        .await
    }
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap()
}

async fn mcp_echo(f: &Fixture) -> serde_json::Value {
    use crate::services::mcp_service::*;
    let services = Box::pin(load_user_tools(
        &f.state.db,
        &f.state.node_ws_manager,
        &f.owner,
    ))
    .await
    .unwrap();
    let service = services
        .iter()
        .find(|s| s.service_id == f.connection.id)
        .unwrap();
    assert!(matches!(service.source, McpToolSource::UserManaged { .. }));
    let endpoint = service
        .endpoints
        .iter()
        .find(|ep| ep.name == "probe")
        .unwrap();
    assert_eq!(endpoint.path, "/probe");
    let prepared = prepare_proxy_tool_call(service, endpoint, &serde_json::json!({})).unwrap();
    let permit = enforce_billing_egress_classification(
        Some(BillingRoutePolicy::Metered(BillingIngress::Mcp)),
        BillingIngress::Mcp,
    )
    .unwrap();
    let (status, body) = Box::pin(execute_tool(
        &f.state.http_client,
        &f.state.db,
        &f.state.encryption_keys,
        &f.state.node_ws_manager,
        &f.state.billing,
        &f.owner,
        &f.owner,
        service,
        endpoint,
        prepared,
        &f.state.jwt_keys,
        &f.state.config,
        &f.state.connection_expiry_notifier,
        &f.state.token_exchange_cache,
        &f.state.cloud_response_cache,
        &McpExecContext {
            calling_app: None,
            principal: Box::new(crate::services::identity_service::PrincipalClaims::Person),
            strict_response_utf8: false,
            execution_permission: None,

            attachment_owner_key: false,
            assistant_chat: None,
            response_body_limit: None,
            actor_user_id: None,
            caller_token: None,
            delegation_restrictions: Default::default(),
            attribution: None,
            org_agent_access: None,
            agent_owner: None,
            operation_scopes: None,
            api_key_id: None,
            api_key_credential_id: None,
            allow_all_nodes: true,
            allowed_node_ids: &[],
        },
        permit,
    ))
    .await
    .unwrap();
    assert_eq!(status, 200);
    serde_json::from_str(&body).unwrap()
}

async fn llm_echo(f: &Fixture, gateway: bool) -> serde_json::Value {
    llm_echo_as(f, gateway, test_auth_user(&f.owner)).await
}

#[path = "llm_gateway_replay.rs"]
mod gateway_replay;

async fn llm_echo_as(
    f: &Fixture,
    gateway: bool,
    auth: crate::mw::auth::AuthUser,
) -> serde_json::Value {
    let response = llm_request_as(f, gateway, auth).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap()
}

async fn llm_request_as(
    f: &Fixture,
    gateway: bool,
    mut auth: crate::mw::auth::AuthUser,
) -> crate::errors::AppResult<axum::response::Response> {
    let mut request = Request::builder()
        .method("POST")
        .uri("/api/v1/llm/openai/v1/chat/completions")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"model":"gpt-4o","messages":[{"role":"user","content":"probe"}]}"#,
        ))
        .unwrap();
    request
        .extensions_mut()
        .insert(BillingRoutePolicy::Metered(if gateway {
            BillingIngress::LlmGateway
        } else {
            BillingIngress::LlmProvider
        }));
    auth.scope = "proxy:*".into();
    if gateway {
        Box::pin(crate::handlers::llm_gateway::gateway_request(
            State(f.state.clone()),
            auth,
            Path("chat/completions".into()),
            request,
        ))
        .await
    } else {
        Box::pin(crate::handlers::llm_gateway::llm_proxy_request(
            State(f.state.clone()),
            auth,
            Path(("openai".into(), "chat/completions".into())),
            request,
        ))
        .await
    }
}

#[tokio::test]
async fn required_provider_connection_names_the_missing_dependency_on_both_llm_routes() {
    let f = fixture().await;
    let db = &f.state.db;
    // Select the legacy model route with its own token. Its additional
    // required provider has a different display name and no connection.
    db.collection::<UserService>(USER_SERVICES)
        .delete_one(doc! {"_id": &f.connection.id})
        .await
        .unwrap();
    insert_provider_token(
        db,
        &f.owner,
        f.catalog.provider_config_id.as_deref().unwrap(),
    )
    .await;
    db.collection::<ServiceProviderRequirement>(REQUIREMENTS)
        .update_one(
            doc! {"service_id": &f.catalog.id},
            doc! {"$set":{"required":true}},
        )
        .await
        .unwrap();
    db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
        .update_one(
            doc! {"_id": &f.provider_id},
            doc! {"$set":{"name":"  GitHub  "}},
        )
        .await
        .unwrap();
    for gateway in [false, true] {
        let err = llm_request_as(&f, gateway, test_auth_user(&f.owner))
            .await
            .unwrap_err();
        assert_eq!(err.status_code(), StatusCode::BAD_REQUEST);
        assert_eq!(err.error_key(), "bad_request");
        assert_eq!(err.error_code(), 1000);
        assert_eq!(
            err.public_message(),
            "Provider 'GitHub' is not connected. Connect it before trying again."
        );
    }
    assert_eq!(f.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn optional_header_reaches_rest_and_mcp_after_listing() {
    let f = fixture().await;
    let mut unrelated_key = sample_api_key("api_key");
    unrelated_key.id = uuid::Uuid::new_v4().to_string();
    unrelated_key.user_id = f.owner.clone();
    unrelated_key.provider_config_id = Some(f.provider_id.clone());
    unrelated_key.connection_id = Some(uuid::Uuid::new_v4().to_string());
    unrelated_key.credential_encrypted = Some(
        records::encrypt(
            &f.state.encryption_keys,
            USER_API_KEYS,
            &unrelated_key.id,
            &unrelated_key.user_id,
            "credential_encrypted",
            b"unselected-modern-token",
        )
        .await
        .unwrap(),
    );
    records::mark_version(
        &mut unrelated_key.secret_context_versions,
        &f.state.encryption_keys,
        "credential_encrypted",
    );
    f.state
        .db
        .collection::<UserApiKey>(USER_API_KEYS)
        .insert_one(unrelated_key)
        .await
        .unwrap();
    for echo in [
        rest_echo(&f).await,
        rest_echo_at(&f, true).await,
        mcp_echo(&f).await,
    ] {
        assert!(
            echo["github"].is_null(),
            "missing legacy credentials must succeed without selecting an arbitrary modern key"
        );
    }
    token_for(&f, &uuid::Uuid::new_v4().to_string(), "other-owner-token").await;
    for echo in [
        rest_echo(&f).await,
        rest_echo_at(&f, true).await,
        mcp_echo(&f).await,
    ] {
        assert!(
            echo["github"].is_null(),
            "another owner's token must not be selected"
        );
    }
    token_for(&f, &f.owner, "owner-optional-token").await;
    for echo in [
        rest_echo(&f).await,
        rest_echo_at(&f, true).await,
        mcp_echo(&f).await,
    ] {
        assert_eq!(echo["github"], "owner-optional-token");
        assert!(echo["authorization"].is_null());
    }
}

#[tokio::test]
async fn optional_header_reaches_both_llm_routes_after_listing() {
    let f = fixture().await;
    for gateway in [false, true] {
        assert!(llm_echo(&f, gateway).await["github"].is_null());
    }
    token_for(&f, &f.owner, "owner-optional-token").await;
    for gateway in [false, true] {
        assert_eq!(
            llm_echo(&f, gateway).await["github"],
            "owner-optional-token"
        );
    }
}

async fn moved_echo_server() -> wiremock::MockServer {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::any())
        .respond_with(|request: &wiremock::Request| {
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "destination": "moved",
                "github": request.headers.get("X-GitHub-Token").map(|v| v.to_str().unwrap()),
                "authorization": request.headers.get("Authorization").map(|v| v.to_str().unwrap()),
            }))
        })
        .mount(&server)
        .await;
    server
}

async fn stored_endpoint(f: &Fixture) -> UserEndpoint {
    f.state
        .db
        .collection::<UserEndpoint>(USER_ENDPOINTS)
        .find_one(doc! { "_id": &f.connection.endpoint_id })
        .await
        .unwrap()
        .unwrap()
}

async fn assert_moved_transports(f: &Fixture, token: Option<&str>) {
    for (ingress, echo) in [
        ("REST id", rest_echo(f).await),
        ("REST slug", rest_echo_at(f, true).await),
        ("MCP", mcp_echo(f).await),
        ("LLM provider", llm_echo(f, false).await),
        ("LLM gateway", llm_echo(f, true).await),
    ] {
        assert_eq!(echo["destination"], "moved", "{ingress}");
        assert_eq!(echo["github"], serde_json::json!(token), "{ingress}");
        assert!(echo["authorization"].is_null(), "{ingress}");
    }
}

#[tokio::test]
async fn no_requirements_follow_catalog_move_preserving_ids_without_forwarding_tokens() {
    let f = fixture().await;
    let moved = moved_echo_server().await;
    token_for(&f, &f.owner, "owner-optional-token").await;
    f.state
        .db
        .collection::<ServiceProviderRequirement>(REQUIREMENTS)
        .delete_many(doc! { "service_id": &f.catalog.id })
        .await
        .unwrap();
    f.state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .update_one(
            doc! { "_id": &f.catalog.id },
            doc! { "$set": { "base_url": moved.uri() } },
        )
        .await
        .unwrap();
    // No reconciliation has run: exercise the stale stored snapshot on every
    // ingress before listing repairs it. No SPR means no token inheritance,
    // even though the owner has a usable legacy token.
    assert_eq!(stored_endpoint(&f).await.url, f.catalog.base_url);
    assert_moved_transports(&f, None).await;
    assert_eq!(stored_endpoint(&f).await.url, f.catalog.base_url);
    let listed = Box::pin(crate::handlers::keys::list_keys(
        State(f.state.clone()),
        test_auth_user(&f.owner),
    ))
    .await
    .unwrap();
    assert!(listed.0.keys.iter().any(|key| {
        key.id == f.connection.id
            && key.catalog_service_id.as_deref() == Some(f.catalog.id.as_str())
    }));
    let retained = automatic_service(&f.state.db, &f.owner, &f.catalog.id).await;
    assert_eq!(retained.id, f.connection.id);
    assert_eq!(retained.endpoint_id, f.connection.endpoint_id);
    let endpoint = stored_endpoint(&f).await;
    assert_eq!(endpoint.id, f.connection.endpoint_id);
    assert_eq!(endpoint.url, moved.uri());
    assert_moved_transports(&f, None).await;
    assert_eq!(moved.received_requests().await.unwrap().len(), 10);
    assert_eq!(f.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn optional_tokens_require_repaired_destination_then_follow_authorized_catalog_move() {
    let f = fixture().await;
    let moved = moved_echo_server().await;
    let held_target = resolved_target(&f).await;
    let token_id = token_for(&f, &f.owner, "owner-optional-token").await;
    f.state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .update_one(
            doc! { "_id": &f.catalog.id },
            doc! { "$set": { "base_url": moved.uri() } },
        )
        .await
        .unwrap();
    let live_target = resolved_target(&f).await;
    assert_eq!(live_target.base_url, moved.uri());
    assert_eq!(stored_endpoint(&f).await.url, f.catalog.base_url);
    // Preserve #1971's stronger optional-token fence: neither the old held
    // target nor the new live target may inherit while storage disagrees.
    for target in [&held_target, &live_target] {
        assert!(matches!(
            optional_credentials(&f, &f.owner, &f.catalog.id, target).await,
            Err(AppError::NotFound(_))
        ));
    }
    let token = f
        .state
        .db
        .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
        .find_one(doc! { "_id": &token_id })
        .await
        .unwrap()
        .unwrap();
    assert!(token.last_used_at.is_none());
    let listed = Box::pin(crate::handlers::keys::list_keys(
        State(f.state.clone()),
        test_auth_user(&f.owner),
    ))
    .await
    .unwrap();
    assert!(listed.0.keys.iter().any(|key| key.id == f.connection.id));
    let retained = automatic_service(&f.state.db, &f.owner, &f.catalog.id).await;
    assert_eq!(retained.id, f.connection.id);
    assert_eq!(retained.endpoint_id, f.connection.endpoint_id);
    assert_eq!(stored_endpoint(&f).await.url, moved.uri());
    // Repair cannot authorize a previously resolved target for the old host.
    assert!(matches!(
        optional_credentials(&f, &f.owner, &f.catalog.id, &held_target).await,
        Err(AppError::NotFound(_))
    ));
    assert_moved_transports(&f, Some("owner-optional-token")).await;
    assert_eq!(moved.received_requests().await.unwrap().len(), 5);
    assert_eq!(f.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn optional_header_llm_service_account_uses_resolved_owner() {
    let f = fixture().await;
    let service_account_id = uuid::Uuid::new_v4().to_string();
    token_for(&f, &service_account_id, "sa-subject-token").await;
    let sa_auth = || {
        let mut auth = test_auth_user(&service_account_id);
        auth.auth_method = crate::mw::auth::AuthMethod::ServiceAccount;
        auth.approval_owner_user_id = Some(f.owner.clone());
        auth
    };
    for gateway in [false, true] {
        assert!(llm_echo_as(&f, gateway, sa_auth()).await["github"].is_null());
    }
    token_for(&f, &f.owner, "resolved-owner-token").await;
    for gateway in [false, true] {
        assert_eq!(
            llm_echo_as(&f, gateway, sa_auth()).await["github"],
            "resolved-owner-token"
        );
    }
}

async fn resolved_target(f: &Fixture) -> crate::services::proxy_service::ProxyTarget {
    crate::services::proxy_service::resolve_proxy_target_by_user_service_id(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        &f.connection.id,
        None,
        Some(&f.catalog.id),
        crate::services::proxy_service::ProxyExecutionContext::new(
            Some(&f.state.connection_expiry_notifier),
            f.state.platform_user_rate_limit,
        ),
    )
    .await
    .unwrap()
    .unwrap()
    .target
}

async fn optional_credentials(
    f: &Fixture,
    owner: &str,
    catalog_id: &str,
    target: &crate::services::proxy_service::ProxyTarget,
) -> AppResult<Vec<crate::services::delegation_service::DelegatedCredential>> {
    crate::services::delegation_service::resolve_optional_auto_provision_credentials(
        &f.state.db,
        &f.state.encryption_keys,
        owner,
        &f.connection.id,
        catalog_id,
        target,
        Some(&f.state.connection_expiry_notifier),
    )
    .await
}

#[tokio::test]
async fn optional_helper_rejects_connection_owner_key_node_and_target_mismatches() {
    let f = fixture().await;
    let target = resolved_target(&f).await;
    let token_id = token_for(&f, &f.owner, "owner-optional-token").await;
    assert!(
        optional_credentials(
            &f,
            &uuid::Uuid::new_v4().to_string(),
            &f.catalog.id,
            &target
        )
        .await
        .unwrap()
        .is_empty()
    );
    assert!(
        optional_credentials(&f, &f.owner, &uuid::Uuid::new_v4().to_string(), &target)
            .await
            .unwrap()
            .is_empty()
    );
    let services = f.state.db.collection::<UserService>(USER_SERVICES);
    for change in [
        doc! { "source": "manual" },
        doc! { "auth_method": "bearer" },
        doc! { "api_key_id": uuid::Uuid::new_v4().to_string() },
        doc! { "node_id": uuid::Uuid::new_v4().to_string() },
        doc! { "is_active": false },
        doc! { "credential_binding": "platform" },
    ] {
        services
            .update_one(doc! { "_id": &f.connection.id }, doc! { "$set": change })
            .await
            .unwrap();
        assert!(
            optional_credentials(&f, &f.owner, &f.catalog.id, &target)
                .await
                .unwrap()
                .is_empty()
        );
        services
            .replace_one(doc! { "_id": &f.connection.id }, &f.connection)
            .await
            .unwrap();
    }
    for mismatch in [
        "url",
        "target_id",
        "catalog",
        "slug",
        "service_url",
        "auth",
        "connection",
        "credential",
    ] {
        let mut target = resolved_target(&f).await;
        match mismatch {
            "url" => target.base_url = "https://unrelated.example".into(),
            "target_id" => target.target_id = Some("unrelated-target".into()),
            "catalog" => target.service.id = uuid::Uuid::new_v4().to_string(),
            "slug" => target.service.slug = "unrelated-service".into(),
            "service_url" => target.service.base_url = "https://unrelated.example".into(),
            "auth" => target.auth_method = "bearer".into(),
            "connection" => target.connection_id = Some(uuid::Uuid::new_v4().to_string()),
            "credential" => target.credential = "selected-modern-token".to_string().into(),
            _ => unreachable!(),
        }
        let result = optional_credentials(&f, &f.owner, &f.catalog.id, &target).await;
        assert!(
            result.is_err() || result.unwrap().is_empty(),
            "{mismatch} must not inherit provider credentials"
        );
    }
    let catalogs = f
        .state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES);
    catalogs
        .update_one(
            doc! { "_id": &f.catalog.id },
            doc! { "$set": { "base_url": "https://changed.example" } },
        )
        .await
        .unwrap();
    assert!(
        optional_credentials(&f, &f.owner, &f.catalog.id, &target)
            .await
            .is_err(),
        "an actual optional-provider route must retain strict live catalog destination binding"
    );
    catalogs
        .replace_one(doc! { "_id": &f.catalog.id }, &f.catalog)
        .await
        .unwrap();
    let endpoints = f.state.db.collection::<UserEndpoint>(USER_ENDPOINTS);
    let endpoint = endpoints
        .find_one(doc! { "_id": &f.connection.endpoint_id })
        .await
        .unwrap()
        .unwrap();
    for change in [
        doc! { "user_id": uuid::Uuid::new_v4().to_string() },
        doc! { "catalog_service_id": uuid::Uuid::new_v4().to_string() },
        doc! { "url": "https://unrelated.example" },
    ] {
        endpoints
            .update_one(
                doc! { "_id": &f.connection.endpoint_id },
                doc! { "$set": change },
            )
            .await
            .unwrap();
        assert!(
            optional_credentials(&f, &f.owner, &f.catalog.id, &target)
                .await
                .is_err()
        );
        endpoints
            .replace_one(doc! { "_id": &f.connection.endpoint_id }, &endpoint)
            .await
            .unwrap();
    }
    let token = f
        .state
        .db
        .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
        .find_one(doc! { "_id": token_id })
        .await
        .unwrap()
        .unwrap();
    assert!(
        token.last_used_at.is_none(),
        "rejected candidates must not materialize tokens"
    );
}

#[tokio::test]
async fn optional_helper_rejects_requirement_made_mandatory_after_target_resolution() {
    let f = fixture().await;
    let target = resolved_target(&f).await;
    let token_id = token_for(&f, &f.owner, "owner-optional-token").await;
    f.state
        .db
        .collection::<ServiceProviderRequirement>(REQUIREMENTS)
        .update_one(
            doc! { "service_id": &f.catalog.id },
            doc! { "$set": { "required": true } },
        )
        .await
        .unwrap();
    assert!(matches!(
        optional_credentials(&f, &f.owner, &f.catalog.id, &target).await,
        Err(AppError::NotFound(_))
    ));
    let token = f
        .state
        .db
        .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
        .find_one(doc! { "_id": token_id })
        .await
        .unwrap()
        .unwrap();
    assert!(token.last_used_at.is_none());
}

#[tokio::test]
async fn optional_manual_and_modern_connections_do_not_inherit_legacy_tokens() {
    let f = fixture().await;
    token_for(&f, &f.owner, "owner-optional-token").await;
    let services = f.state.db.collection::<UserService>(USER_SERVICES);
    services
        .update_one(
            doc! { "_id": &f.connection.id },
            doc! { "$set": { "source": "manual" } },
        )
        .await
        .unwrap();
    for echo in [rest_echo(&f).await, mcp_echo(&f).await] {
        assert!(echo["github"].is_null());
    }
    let mut key = sample_api_key("api_key");
    key.id = uuid::Uuid::new_v4().to_string();
    key.user_id = f.owner.clone();
    key.connection_id = Some(uuid::Uuid::new_v4().to_string());
    key.provider_config_id = Some(f.provider_id.clone());
    key.credential_encrypted = Some(
        records::encrypt(
            &f.state.encryption_keys,
            USER_API_KEYS,
            &key.id,
            &key.user_id,
            "credential_encrypted",
            b"selected-modern-token",
        )
        .await
        .unwrap(),
    );
    records::mark_version(
        &mut key.secret_context_versions,
        &f.state.encryption_keys,
        "credential_encrypted",
    );
    f.state
        .db
        .collection::<UserApiKey>(USER_API_KEYS)
        .insert_one(&key)
        .await
        .unwrap();
    services.update_one(doc! { "_id": &f.connection.id }, doc! { "$set": { "api_key_id": &key.id, "auth_method": "bearer", "auth_key_name": "Authorization" } }).await.unwrap();
    for echo in [rest_echo(&f).await, mcp_echo(&f).await] {
        assert!(echo["github"].is_null());
        assert_eq!(echo["authorization"], "Bearer selected-modern-token");
    }
}
