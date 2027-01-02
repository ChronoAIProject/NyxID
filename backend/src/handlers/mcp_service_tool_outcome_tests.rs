//! End-to-end tests for structured per-call service tool outcomes (#3149).
use super::*;
use crate::{
    models::{
        assistant_conversation::{AssistantConversation, COLLECTION_NAME as CONVERSATIONS},
        downstream_service::{self, DownstreamService},
        service_endpoint::{
            self, EndpointRisk, ExecutionKind, OperationResponseContract, PublicationState,
            ServiceEndpoint,
        },
        user_service,
    },
    services::{
        assistant_authority_tests::{Fixture, connected, direct_fixture, orchestrator_fixture},
        assistant_nyxagent as engine,
        service_endpoint_service::{self, EndpointInput},
        user_api_key_service::{self, CreateApiKeyParams},
    },
};
use axum::body::to_bytes;
use mongodb::bson::{self, doc};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

struct CmaFixture {
    f: Fixture,
    server: MockServer,
    connection_id: String,
    catalog_id: String,
}

async fn setup_cma_fixture(name: &str, specialist: bool) -> CmaFixture {
    let f = if specialist {
        Box::pin(direct_fixture(name)).await
    } else {
        Box::pin(orchestrator_fixture(name)).await
    };
    let server = MockServer::start().await;
    let (catalog_id, connection_id) =
        connect_synthetic_cma(&f.state, &f.owner, "cma", &server.uri(), true).await;
    CmaFixture {
        f,
        server,
        connection_id,
        catalog_id,
    }
}

async fn connect_synthetic_cma(
    state: &AppState,
    owner: &str,
    slug: &str,
    base_url: &str,
    with_credential: bool,
) -> (String, String) {
    let mut catalog = downstream_service::test_helpers::dummy_service();
    catalog.id = Uuid::new_v4().to_string();
    catalog.slug = format!("synthetic-{slug}-{}", Uuid::new_v4().simple());
    catalog.name = format!("Synthetic {slug}");
    catalog.created_by = "system".into();
    catalog.requires_user_credential = true;
    catalog.base_url = base_url.to_owned();
    state
        .db
        .collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(&catalog)
        .await
        .unwrap();

    for (ep_name, ep_path) in [
        ("get_api_v1_agents", "/api/v1/agents"),
        ("get_api_v1_sandboxes", "/api/v1/sandboxes"),
    ] {
        let row = service_endpoint_service::endpoint_from_input(
            &catalog.id,
            EndpointInput {
                data_scope: None,
                cost_class: None,
                execution: ExecutionKind::HttpOperation,
                async_operation: None,
                name: ep_name.into(),
                description: Some(format!("List {ep_name}")),
                method: "GET".into(),
                path: ep_path.into(),
                target_id: None,
                parameters: None,
                request_body_schema: None,
                request_content_type: None,
                request_body_required: false,
                response_description: None,
                response: OperationResponseContract::default(),
                risk: Some(EndpointRisk::Read),
                supports_idempotency_key: false,
            },
            PublicationState::Published,
        );
        state
            .db
            .collection::<ServiceEndpoint>(service_endpoint::COLLECTION_NAME)
            .insert_one(row)
            .await
            .unwrap();
    }

    let connection_id = connected(&state.db, owner, slug, base_url).await;
    let mut update = doc! {
        "catalog_service_id": &catalog.id,
        "auth_method": "bearer",
    };
    if with_credential {
        let credential = user_api_key_service::create_api_key(
            &state.db,
            &state.encryption_keys,
            owner,
            CreateApiKeyParams {
                label: "Synthetic CMA token",
                credential_type: "bearer",
                credential: "cma-secret-bearer-token-do-not-leak",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "active",
                source: None,
                source_id: None,
            },
        )
        .await
        .unwrap();
        update.insert("api_key_id", &credential.id);
    }
    state
        .db
        .collection::<bson::Document>(user_service::COLLECTION_NAME)
        .update_one(doc! { "_id": &connection_id }, doc! { "$set": update })
        .await
        .unwrap();
    (catalog.id, connection_id)
}

async fn connect_generic_proxy(
    state: &AppState,
    owner: &str,
    slug: &str,
    base_url: &str,
) -> String {
    let connection_id = connected(&state.db, owner, slug, base_url).await;
    let credential = user_api_key_service::create_api_key(
        &state.db,
        &state.encryption_keys,
        owner,
        CreateApiKeyParams {
            label: "Synthetic generic proxy token",
            credential_type: "bearer",
            credential: "generic-secret-token-do-not-leak",
            access_token: None,
            refresh_token: None,
            token_scopes: None,
            expires_at: None,
            provider_config_id: None,
            connection_id: None,
            oauth_client_id: None,
            oauth_client_secret: None,
            status: "active",
            source: None,
            source_id: None,
        },
    )
    .await
    .unwrap();
    state
        .db
        .collection::<bson::Document>(user_service::COLLECTION_NAME)
        .update_one(
            doc! { "_id": &connection_id },
            doc! { "$set": { "api_key_id": &credential.id, "auth_method": "bearer" } },
        )
        .await
        .unwrap();
    connection_id
}

async fn chat_auth(f: &Fixture) -> McpAuthContext {
    let key = crate::services::assistant_agent_credential_service::load_for_conversation(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        &f.row.id,
    )
    .await
    .unwrap()
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("x-api-key", key.raw_key.parse().unwrap());
    authenticate_mcp(&f.state, &headers, false).await.unwrap()
}

async fn invoke_mcp(
    f: &Fixture,
    auth: &McpAuthContext,
    name: &str,
    args: Value,
) -> (StatusCode, Value) {
    let response = Box::pin(handle_tools_call(
        &f.state,
        auth,
        None,
        &JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: Some(json!({ "name": name, "arguments": args })),
        },
        false,
        crate::services::billing::route_inventory::internal_node_dispatch_permit(),
    ))
    .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    (status, body)
}

async fn invoke_via_call_tool(
    f: &Fixture,
    auth: &McpAuthContext,
    tool_name: &str,
    args: Value,
) -> (StatusCode, Value) {
    invoke_mcp(
        f,
        auth,
        "nyx__call_tool",
        json!({ "tool_name": tool_name, "arguments_json": args.to_string() }),
    )
    .await
}

async fn last_active_activity_json(f: &Fixture) -> Value {
    let doc = f
        .state
        .db
        .collection::<bson::Document>(CONVERSATIONS)
        .find_one(doc! { "_id": &f.row.id, "user_id": &f.owner })
        .await
        .unwrap()
        .unwrap();
    let json = serde_json::to_value(doc).unwrap();
    json["active_turn"]["activities"]
        .as_array()
        .and_then(|rows| rows.last())
        .cloned()
        .expect("expected active_turn activity")
}

async fn failed_reply(f: &Fixture, code: &str) -> Value {
    let id = Uuid::new_v4().to_string();
    engine::finish_turn(
        &f.state.db,
        &f.row,
        &f.row.credential_api_key_id,
        &id,
        &engine::TurnResult {
            text: String::new(),
            session_id: None,
            response_id: None,
            error: Some(engine::TurnError::new(code)),
        },
    )
    .await
    .unwrap();
    let row = engine::messages(&f.state.db, &f.owner, &f.row.id, 1, None)
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(row.id, id);
    json!(crate::handlers::assistant_nyxagent::MessageResponse::from(
        row
    ))
}

#[tokio::test]
async fn failed_reply_native_argument_refusals_never_dispatched() {
    let f = Box::pin(orchestrator_fixture("invalid_native")).await;
    let auth = chat_auth(&f).await;
    for (name, args) in [
        (
            "nyx__call_tool",
            json!({"tool_name":"nyxid__list_schedules","arguments_json":"{"}),
        ),
        ("nyxid__list_schedules", json!({"unexpected":true})),
    ] {
        let (_, body) = invoke_mcp(&f, &auth, name, args).await;
        assert_eq!(body["result"]["isError"], true, "{body}");
        let activity = last_active_activity_json(&f).await;
        assert_eq!(
            activity["service_outcome"]["stage"], "invalid_request",
            "{activity}"
        );
        assert_ne!(activity["action_class"], "read");
    }
}

#[tokio::test]
async fn failed_reply_native_read_needs_no_review_and_retry_is_admitted() {
    let f = Box::pin(orchestrator_fixture("failed_read")).await;
    let auth = chat_auth(&f).await;
    let (_, body) = invoke_mcp(&f, &auth, "nyxid__read_tool_result", json!({})).await;
    assert_eq!(body["result"]["isError"], true, "{body}");
    let reply = failed_reply(&f, "outcome_unknown").await;
    let outcome = &reply["action_outcome"];
    assert_eq!(outcome["actions"][0]["status"], "failed");
    assert_eq!(
        outcome["actions"][0]["summary"],
        "Failed: nyxid__read_tool_result"
    );
    assert_eq!(
        outcome["summary"],
        "Nothing was changed. You can try again."
    );
    assert_eq!(outcome["retry_warning"], Value::Null);
    let preview = engine::recovery_for_message(
        &f.state.db,
        &f.owner,
        &f.row.id,
        reply["id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(preview.status, "available", "{}", preview.reason);
    let retry: engine::TurnRequest = serde_json::from_value(json!({
        "conversation_id":f.row.id, "text":preview.text, "retry_of":reply["turn_id"],
    }))
    .unwrap();
    engine::begin_turn(&f.state.db, &f.owner, &retry, &f.state.encryption_keys)
        .await
        .unwrap();
}

#[tokio::test]
async fn failed_reply_connected_read_is_failed_even_after_a_server_error() {
    let fx = setup_cma_fixture("failed_connected_read", false).await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&fx.server)
        .await;
    let auth = chat_auth(&fx.f).await;
    invoke_via_call_tool(&fx.f, &auth, "cma__get_api_v1_agents", json!({})).await;
    let activity = last_active_activity_json(&fx.f).await;
    assert_eq!(activity["service_outcome"]["downstream_status"], 503);
    assert_eq!(activity["action_class"], "read");
    let reply = failed_reply(&fx.f, "model_interrupted").await;
    let outcome = &reply["action_outcome"];
    assert_eq!(outcome["actions"][0]["status"], "failed");
    assert_eq!(outcome["retry_warning"], Value::Null);
}

#[tokio::test]
async fn failed_reply_wrapped_change_uses_decoded_arguments() {
    let f = Box::pin(orchestrator_fixture("wrapped_change")).await;
    let auth = chat_auth(&f).await;
    invoke_via_call_tool(
        &f,
        &auth,
        "nyxid__settings_link",
        json!({"area":"triggers","instruction":"test"}),
    )
    .await;
    assert_eq!(
        last_active_activity_json(&f).await["action_class"],
        "change"
    );
}

#[tokio::test]
async fn failed_reply_silent_model_does_not_end_a_running_change() {
    let f = Box::pin(orchestrator_fixture("running_change")).await;
    engine::activity_started_with_identity(
        &f.state.db,
        &f.owner,
        &f.row.id,
        f.chat.turn_id.as_deref().unwrap(),
        "send",
        None,
        None,
        None,
        Some(ActivityClass::Change),
    )
    .await
    .unwrap()
    .unwrap();
    let reply = failed_reply(&f, "model_silent").await;
    assert_eq!(reply["error_code"], "model_silent");
    assert!(reply["activities"][0]["ended_at"].is_null());
    assert_eq!(reply["action_outcome"]["actions"][0]["status"], "uncertain");
    assert!(reply["action_outcome"]["retry_warning"].is_string());
}

#[tokio::test]
async fn cma_200_empty_inventory_preserves_outcome_across_direct_universal_and_generic_proxy() {
    let fx = setup_cma_fixture("outcome_cma_200_empty", false).await;
    let generic_conn =
        connect_generic_proxy(&fx.f.state, &fx.f.owner, "cma_raw", &fx.server.uri()).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"items":[]}"#))
        .expect(3)
        .mount(&fx.server)
        .await;
    let auth = chat_auth(&fx.f).await;

    // 1. Direct MCP endpoint tool
    let (http_status, direct) = invoke_mcp(&fx.f, &auth, "cma__get_api_v1_agents", json!({})).await;
    assert_eq!(http_status, StatusCode::OK);
    assert_eq!(direct["result"]["isError"], false, "{direct}");
    assert_eq!(direct["result"]["content"][0]["text"], r#"{"items":[]}"#);
    assert_eq!(
        direct["result"]["structuredContent"]["nyxid_service_outcome"],
        json!({
            "stage": "downstream",
            "downstream_status": 200,
            "operation": "get_api_v1_agents",
            "connection_id": fx.connection_id,
        })
    );

    // 2. Universal nyx__call_tool wrapper
    let (_, wrapped) =
        invoke_via_call_tool(&fx.f, &auth, "cma__get_api_v1_agents", json!({})).await;
    assert_eq!(wrapped["result"]["isError"], false, "{wrapped}");
    assert_eq!(wrapped["result"]["content"][0]["text"], r#"{"items":[]}"#);
    assert_eq!(
        wrapped["result"]["structuredContent"]["nyxid_service_outcome"],
        json!({
            "stage": "downstream",
            "downstream_status": 200,
            "operation": "get_api_v1_agents",
            "connection_id": fx.connection_id,
        })
    );

    // 3. Generic proxy <slug>__request
    let (_, generic) = invoke_via_call_tool(
        &fx.f,
        &auth,
        "cma_raw__request",
        json!({ "method": "GET", "path": "/api/v1/agents" }),
    )
    .await;
    assert_eq!(generic["result"]["isError"], false, "{generic}");
    assert_eq!(generic["result"]["content"][0]["text"], r#"{"items":[]}"#);
    assert_eq!(
        generic["result"]["structuredContent"]["nyxid_service_outcome"],
        json!({
            "stage": "downstream",
            "downstream_status": 200,
            "operation": "request",
            "connection_id": generic_conn,
        })
    );

    // Settlement + history persistence
    let current = engine::get(&fx.f.state.db, &fx.f.owner, &fx.f.row.id)
        .await
        .unwrap();
    fx.f.finish_turn(&current).await;
    let (_, messages) = engine::history_page(&fx.f.state.db, &fx.f.owner, &fx.f.row.id, 20, None)
        .await
        .unwrap();
    let assistant_msg = messages
        .into_iter()
        .find(|m| m.role == "assistant")
        .expect("assistant message");
    assert_eq!(assistant_msg.activities.len(), 3);
    let projected: Vec<Value> = assistant_msg
        .activities
        .into_iter()
        .map(|a| {
            serde_json::to_value(super::super::assistant_nyxagent::ActivityResponse::from(a))
                .unwrap()
        })
        .collect();
    assert_eq!(
        projected[0]["service_outcome"],
        json!({
            "stage": "downstream",
            "downstream_status": 200,
            "operation": "get_api_v1_agents",
            "connection_id": fx.connection_id,
        })
    );
    assert_eq!(
        projected[2]["service_outcome"],
        json!({
            "stage": "downstream",
            "downstream_status": 200,
            "operation": "request",
            "connection_id": generic_conn,
        })
    );
}

#[tokio::test]
async fn trace_http_mcp_failure_then_success_uses_the_authenticated_turn() {
    let fx = setup_cma_fixture("trace_mcp_http", false).await;
    let attempts = std::sync::atomic::AtomicUsize::new(0);
    Mock::given(method("GET"))
        .and(path("/api/v1/agents"))
        .respond_with(move |_: &wiremock::Request| {
            if attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                ResponseTemplate::new(503).set_body_json(json!({"error":"acknowledgement_denied"}))
            } else {
                ResponseTemplate::new(200).set_body_json(json!({"items":[]}))
            }
        })
        .expect(2)
        .mount(&fx.server)
        .await;
    let f = &fx.f;
    let turn = f.chat.turn_id.as_deref().unwrap();
    for (status, expected) in [(503, "failed"), (200, "success")] {
        let (body, trace) = crate::test_utils::traced_turn_post(
            &f.state,
            &f.row,
            "/mcp",
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
                "name":"nyx__call_tool","arguments":{"tool_name":"cma__get_api_v1_agents","arguments_json":"{}"}
            }}),
        ).await;
        let result = &body["result"];
        assert_eq!(result["isError"], status != 200, "{body}");
        let outcome = &result["structuredContent"]["nyxid_service_outcome"];
        assert_eq!(outcome["downstream_status"], status, "{body}");
        let end = trace
            .iter()
            .find(|r| r["stage"] == "mcp" && r["phase"] == "end")
            .unwrap();
        assert_eq!(end["turn_id"], turn);
        assert_eq!(end["tool_family"], "service_execution");
        assert_eq!(end["tool_outcome"], expected);
        if status == 503 {
            assert_eq!(end["failure_kind"], "downstream");
        } else {
            assert!(end.get("failure_kind").is_none());
        }
        assert!(!json!(trace).to_string().contains("cma__"));
    }
    fx.server.verify().await;
}

#[tokio::test]
async fn distinguishes_downstream_401_not_authenticated_from_outer_mcp_200_and_redacts_detail() {
    let fx = setup_cma_fixture("outcome_downstream_401", false).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents"))
        .respond_with(ResponseTemplate::new(401).set_body_json(
            json!({"code": "not_authenticated", "detail": "secret-upstream-detail"}),
        ))
        .expect(1)
        .mount(&fx.server)
        .await;
    let auth = chat_auth(&fx.f).await;

    let (http_status, body) =
        invoke_via_call_tool(&fx.f, &auth, "cma__get_api_v1_agents", json!({})).await;
    assert_eq!(http_status, StatusCode::OK);
    assert_eq!(body["result"]["isError"], true, "{body}");
    let outcome = &body["result"]["structuredContent"]["nyxid_service_outcome"];
    assert_eq!(
        outcome,
        &json!({
            "stage": "downstream",
            "downstream_status": 401,
            "error_code": "not_authenticated",
            "operation": "get_api_v1_agents",
            "connection_id": fx.connection_id,
        })
    );
    assert!(!outcome.to_string().contains("secret-upstream-detail"));

    let activity = last_active_activity_json(&fx.f).await;
    assert_eq!(&activity["service_outcome"], outcome);
    assert!(!activity.to_string().contains("secret-upstream-detail"));
}

#[tokio::test]
async fn distinguishes_downstream_503_temporarily_unavailable_from_401_auth_refusal() {
    let fx = setup_cma_fixture("outcome_downstream_503", false).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes"))
        .respond_with(ResponseTemplate::new(503).set_body_json(
            json!({"code": "temporarily_unavailable", "detail": "backend overloaded"}),
        ))
        .expect(1)
        .mount(&fx.server)
        .await;
    let auth = chat_auth(&fx.f).await;

    let (http_status, body) =
        invoke_via_call_tool(&fx.f, &auth, "cma__get_api_v1_sandboxes", json!({})).await;
    assert_eq!(http_status, StatusCode::OK);
    assert_eq!(body["result"]["isError"], true, "{body}");
    let outcome = &body["result"]["structuredContent"]["nyxid_service_outcome"];
    assert_eq!(
        outcome,
        &json!({
            "stage": "downstream",
            "downstream_status": 503,
            "error_code": "temporarily_unavailable",
            "operation": "get_api_v1_sandboxes",
            "connection_id": fx.connection_id,
        })
    );
    let activity = last_active_activity_json(&fx.f).await;
    assert_eq!(&activity["service_outcome"], outcome);
}

#[tokio::test]
async fn distinguishes_pre_dispatch_policy_refusals_from_downstream_401() {
    // 1. Ungranted specialist service gate (pre-dispatch policy refusal, no downstream_status)
    let fx = setup_cma_fixture("outcome_policy_refusal", true).await;
    let auth = chat_auth(&fx.f).await;

    let (http_status, body) =
        invoke_via_call_tool(&fx.f, &auth, "cma__get_api_v1_agents", json!({})).await;
    assert_eq!(http_status, StatusCode::OK);
    assert_eq!(body["result"]["isError"], true, "{body}");
    let outcome = &body["result"]["structuredContent"]["nyxid_service_outcome"];
    assert_eq!(outcome["stage"], "policy_refusal", "{body}");
    assert!(outcome.get("downstream_status").is_none(), "{outcome}");
    assert_eq!(outcome["operation"], "get_api_v1_agents");
    let activity = last_active_activity_json(&fx.f).await;
    assert_eq!(activity["service_outcome"]["stage"], "policy_refusal");
    assert!(
        activity["service_outcome"]
            .get("downstream_status")
            .is_none()
    );

    // 2. Explicit Deny approval policy on orchestrator (no downstream_status)
    let fx_deny = setup_cma_fixture("outcome_policy_approval_deny", false).await;
    let now = chrono::Utc::now();
    fx_deny
        .f
        .state
        .db
        .collection::<crate::models::service_approval_config::ServiceApprovalConfig>(
            crate::models::service_approval_config::COLLECTION_NAME,
        )
        .insert_one(
            crate::models::service_approval_config::ServiceApprovalConfig {
                id: Uuid::new_v4().to_string(),
                user_id: fx_deny.f.owner.clone(),
                service_id: fx_deny.catalog_id.clone(),
                service_name: "Synthetic cma".into(),
                approval_required: true,
                approval_mode: crate::models::service_approval_config::ApprovalMode::PerRequest,
                rules: vec![],
                default_effect: Some(crate::models::service_approval_config::ApprovalEffect::Deny),
                disabled: false,
                grant_expiry_days: None,
                approvers: Default::default(),
                created_at: now,
                updated_at: now,
            },
        )
        .await
        .unwrap();
    let auth_deny = chat_auth(&fx_deny.f).await;
    let (_, denied) =
        invoke_via_call_tool(&fx_deny.f, &auth_deny, "cma__get_api_v1_agents", json!({})).await;
    assert_eq!(denied["result"]["isError"], true, "{denied}");
    let denied_outcome = &denied["result"]["structuredContent"]["nyxid_service_outcome"];
    assert_eq!(denied_outcome["stage"], "policy_refusal", "{denied}");
    assert!(denied_outcome.get("downstream_status").is_none());
    assert_eq!(denied_outcome["error_code"], "approval_denied");
    let denied_activity = last_active_activity_json(&fx_deny.f).await;
    assert_eq!(&denied_activity["service_outcome"], denied_outcome);
    let refused = program_call(&fx_deny.f, &auth_deny, "cma__get_api_v1_agents", "{}").await;
    assert!(matches!(refused.disposition, program::Disposition::NotSent));
    assert!(fx_deny.server.received_requests().await.unwrap().is_empty());
    let previous = last_active_activity_json(&fx_deny.f).await;
    assert_eq!(&previous["service_outcome"], denied_outcome);

    // The outer program label must not change the recorded inner policy decision.
    programs_tests::enable(&fx_deny.f).await;
    let key = programs_tests::chat_key(&fx_deny.f).await;
    let result = Box::pin(programs_tests::run(
        &fx_deny.f,
        &key,
        json!({"code":"return await nyx.cma.get_api_v1_agents({})"}),
        false,
    ))
    .await;
    assert_eq!(result["status"], "error", "{result}");
    let inner = last_active_activity_json(&fx_deny.f).await;
    assert_ne!(inner["id"], previous["id"]);
    assert_eq!(&inner["service_outcome"], denied_outcome);
    assert!(fx_deny.server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn distinguishes_connection_unavailable_from_downstream_errors() {
    let f = Box::pin(orchestrator_fixture("outcome_connection_unavailable")).await;
    let server = MockServer::start().await;
    let (_catalog_id, connection_id) =
        connect_synthetic_cma(&f.state, &f.owner, "cma", &server.uri(), false).await;
    let auth = chat_auth(&f).await;

    let (http_status, body) =
        invoke_via_call_tool(&f, &auth, "cma__get_api_v1_agents", json!({})).await;
    assert_eq!(http_status, StatusCode::OK);
    assert_eq!(body["result"]["isError"], true, "{body}");
    let outcome = &body["result"]["structuredContent"]["nyxid_service_outcome"];
    assert_eq!(outcome["stage"], "connection_unavailable", "{body}");
    assert!(outcome.get("downstream_status").is_none(), "{outcome}");
    assert_eq!(outcome["connection_id"], connection_id);
    let activity = last_active_activity_json(&f).await;
    assert_eq!(&activity["service_outcome"], outcome);
}

#[tokio::test]
async fn distinguishes_transport_unreachable_from_transport_unknown() {
    // 1. Proven pre-dispatch unreachable (connection refused on closed port)
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = closed_listener.local_addr().unwrap();
    drop(closed_listener);

    let f_unreachable = Box::pin(orchestrator_fixture("outcome_transport_unreachable")).await;
    let (_, unreachable_conn) = connect_synthetic_cma(
        &f_unreachable.state,
        &f_unreachable.owner,
        "cma",
        &format!("http://{closed_addr}"),
        true,
    )
    .await;
    let auth_u = chat_auth(&f_unreachable).await;
    let (_, body_u) =
        invoke_via_call_tool(&f_unreachable, &auth_u, "cma__get_api_v1_agents", json!({})).await;
    assert_eq!(body_u["result"]["isError"], true, "{body_u}");
    let outcome_u = &body_u["result"]["structuredContent"]["nyxid_service_outcome"];
    assert_eq!(outcome_u["stage"], "transport_unreachable", "{body_u}");
    assert!(outcome_u.get("downstream_status").is_none());
    assert_eq!(outcome_u["connection_id"], unreachable_conn);
    let activity_u = last_active_activity_json(&f_unreachable).await;
    assert_eq!(&activity_u["service_outcome"], outcome_u);
    let unsent = program_call(&f_unreachable, &auth_u, "cma__get_api_v1_agents", "{}").await;
    assert!(matches!(unsent.disposition, program::Disposition::NotSent));
    let inner = last_active_activity_json(&f_unreachable).await;
    assert_ne!(inner["id"], activity_u["id"]);
    assert_eq!(&inner["service_outcome"], outcome_u);

    // 2. Post-dispatch unknown (accepts TCP, reads HTTP request, drops before sending status line)
    let drop_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let drop_addr = drop_listener.local_addr().unwrap();
    let recorder = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut socket, _) = drop_listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            assert!(socket.read(&mut buf).await.unwrap() > 0);
            drop(socket);
        }
    });

    let f_unknown = Box::pin(orchestrator_fixture("outcome_transport_unknown")).await;
    let (_, unknown_conn) = connect_synthetic_cma(
        &f_unknown.state,
        &f_unknown.owner,
        "cma",
        &format!("http://{drop_addr}"),
        true,
    )
    .await;
    let auth_k = chat_auth(&f_unknown).await;
    let (_, body_k) =
        invoke_via_call_tool(&f_unknown, &auth_k, "cma__get_api_v1_agents", json!({})).await;
    assert_eq!(body_k["result"]["isError"], true, "{body_k}");
    let outcome_k = &body_k["result"]["structuredContent"]["nyxid_service_outcome"];
    assert_eq!(outcome_k["stage"], "transport_unknown", "{body_k}");
    assert!(outcome_k.get("downstream_status").is_none());
    assert_eq!(outcome_k["connection_id"], unknown_conn);
    let activity_k = last_active_activity_json(&f_unknown).await;
    assert_eq!(&activity_k["service_outcome"], outcome_k);
    let lost = program_call(&f_unknown, &auth_k, "cma__get_api_v1_agents", "{}").await;
    assert!(matches!(lost.disposition, program::Disposition::Failed));
    tokio::time::timeout(Duration::from_secs(5), recorder)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        last_active_activity_json(&f_unknown).await["service_outcome"],
        *outcome_k
    );
}

#[tokio::test]
async fn a_refused_connection_after_a_post_redirect_is_not_a_pre_dispatch_failure() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let f = Box::pin(orchestrator_fixture("outcome_redirect_connect")).await;
    connect_generic_proxy(&f.state, &f.owner, "orders", &url).await;
    let auth = chat_auth(&f).await;
    let first_hop = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        drop(listener);
        let mut request = tokio::io::BufReader::new(socket);
        let mut line = String::new();
        use tokio::io::AsyncBufReadExt;
        request.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("POST /orders "));
        loop {
            line.clear();
            assert!(request.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
        }
        request.get_mut().write_all(
            b"HTTP/1.1 303 See Other\r\nLocation: /receipt\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ).await.unwrap();
    });

    let (_, body) = invoke_via_call_tool(
        &f,
        &auth,
        "orders__request",
        json!({"method":"POST","path":"/orders"}),
    )
    .await;
    let outcome = &body["result"]["structuredContent"]["nyxid_service_outcome"];
    assert_eq!(outcome["stage"], "transport_unknown", "{body}");
    assert!(outcome.get("downstream_status").is_none());
    first_hop.await.unwrap();
    assert_eq!(
        last_active_activity_json(&f).await["service_outcome"],
        *outcome
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn distinguishes_response_body_read_failure_after_status_with_preserved_status() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let _ = socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 4096\r\n\r\n{\"partial\":",
                )
                .await;
            let _ = socket.flush().await;
            drop(socket);
        }
    });

    let f = Box::pin(orchestrator_fixture("outcome_response_body_read")).await;
    let (_, conn_id) =
        connect_synthetic_cma(&f.state, &f.owner, "cma", &format!("http://{addr}"), true).await;
    let auth = chat_auth(&f).await;

    let (_, body) = invoke_via_call_tool(&f, &auth, "cma__get_api_v1_agents", json!({})).await;
    assert_eq!(body["result"]["isError"], true, "{body}");
    let outcome = &body["result"]["structuredContent"]["nyxid_service_outcome"];
    assert_eq!(
        outcome,
        &json!({
            "stage": "response_body",
            "downstream_status": 200,
            "error_code": "response_body_read_failed",
            "operation": "get_api_v1_agents",
            "connection_id": conn_id,
        })
    );
    let activity = last_active_activity_json(&f).await;
    assert_eq!(&activity["service_outcome"], outcome);
}

#[tokio::test]
async fn distinguishes_stopped_turn_when_call_observes_stop() {
    let fx = setup_cma_fixture("outcome_turn_stopped", false).await;
    let auth = chat_auth(&fx.f).await;
    let turn_id = fx.f.row.active_turn.as_ref().unwrap().turn_id.clone();
    // Simulate a call that already passed ingress activity recording and then
    // observes Stop during pre-dispatch revalidation inside execution.
    let activity_id = engine::activity_started_with_identity(
        &fx.f.state.db,
        &fx.f.owner,
        &fx.f.row.id,
        &turn_id,
        "tool",
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    fx.f.state
        .db
        .collection::<AssistantConversation>(CONVERSATIONS)
        .update_one(
            doc! { "_id": &fx.f.row.id, "user_id": &fx.f.owner },
            doc! { "$set": { "active_turn.stop_requested": true } },
        )
        .await
        .unwrap();

    let request = JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(json!(1)),
        method: "tools/call".into(),
        params: Some(json!({
            "name": "cma__get_api_v1_agents",
            "arguments": {},
        })),
    };
    let response = crate::services::machine_activity_service::ACTIVITY_ID
        .scope(
            Some(activity_id.clone()),
            Box::pin(dispatch_service_tool(
                &fx.f.state,
                &auth,
                None,
                &request,
                "cma__get_api_v1_agents",
                json!({}),
                crate::services::billing::route_inventory::internal_node_dispatch_permit(),
                None,
            )),
        )
        .await;
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["result"]["isError"], true, "{body}");
    let outcome = &body["result"]["structuredContent"]["nyxid_service_outcome"];
    assert_eq!(outcome["stage"], "turn_stopped", "{body}");
    assert!(outcome.get("downstream_status").is_none());
    assert_eq!(outcome["connection_id"], fx.connection_id);
}

#[tokio::test]
async fn cma_200_with_items_preserves_body_and_outcome_across_agents_and_sandboxes() {
    let fx = setup_cma_fixture("outcome_cma_200_items", false).await;
    let agents_body = r#"{"items":[{"id":"agent-1","status":"running"}]}"#;
    let sandboxes_body = r#"{"items":[{"id":"sbx-1","status":"ready"}]}"#;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_string(agents_body))
        .expect(1)
        .mount(&fx.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes"))
        .respond_with(ResponseTemplate::new(200).set_body_string(sandboxes_body))
        .expect(1)
        .mount(&fx.server)
        .await;
    let auth = chat_auth(&fx.f).await;

    let (_, agents) = invoke_via_call_tool(&fx.f, &auth, "cma__get_api_v1_agents", json!({})).await;
    assert_eq!(agents["result"]["isError"], false, "{agents}");
    assert_eq!(agents["result"]["content"][0]["text"], agents_body);
    assert_eq!(
        agents["result"]["structuredContent"]["nyxid_service_outcome"],
        json!({
            "stage": "downstream",
            "downstream_status": 200,
            "operation": "get_api_v1_agents",
            "connection_id": fx.connection_id,
        })
    );

    let (_, sandboxes) =
        invoke_via_call_tool(&fx.f, &auth, "cma__get_api_v1_sandboxes", json!({})).await;
    assert_eq!(sandboxes["result"]["isError"], false, "{sandboxes}");
    assert_eq!(sandboxes["result"]["content"][0]["text"], sandboxes_body);
    assert_eq!(
        sandboxes["result"]["structuredContent"]["nyxid_service_outcome"],
        json!({
            "stage": "downstream",
            "downstream_status": 200,
            "operation": "get_api_v1_sandboxes",
            "connection_id": fx.connection_id,
        })
    );
}

#[test]
fn synthetic_assistant_policy_401_classifies_as_policy_refusal_without_downstream_status() {
    // Future-proofs against synthetic 401 AssistantPolicy refusals (e.g. PR #2933).
    let response = mcp_service::ToolResponse::synthetic_policy_refusal_for_test(
        401,
        json!({
            "error": "cma_turn_authentication_refused",
            "message": "Stop calling CMA in this turn after 401 not_authenticated.",
        }),
    );
    assert!(response.is_policy_refusal());
    assert_eq!(response.status, 401);
    assert_eq!(response.wire_downstream_status(), None);
    let outcome = tool_response_service_outcome(
        response.is_policy_refusal(),
        &response.text,
        response.wire_downstream_status(),
        response.product_error_code(),
        response.response_body_error_code(),
        false,
        "get_api_v1_sandboxes",
        Some("conn-cma-1".into()),
    );
    assert_eq!(outcome.stage, "policy_refusal");
    assert_eq!(outcome.downstream_status, None);
    assert_eq!(
        outcome.error_code.as_deref(),
        Some("cma_turn_authentication_refused")
    );
    assert_eq!(outcome.operation.as_deref(), Some("get_api_v1_sandboxes"));
    assert_eq!(outcome.connection_id.as_deref(), Some("conn-cma-1"));
}

#[tokio::test]
async fn unknown_provider_error_code_and_html_error_page_preserve_status_without_leaking_code() {
    let fx = setup_cma_fixture("outcome_unknown_code_html", false).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents"))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_json(json!({"code": "account_alice_secret_42", "detail": "private"})),
        )
        .expect(1)
        .mount(&fx.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes"))
        .respond_with(ResponseTemplate::new(502).set_body_raw(
            "<!DOCTYPE html><html><body>Bad Gateway secret</body></html>",
            "text/html",
        ))
        .expect(1)
        .mount(&fx.server)
        .await;
    let auth = chat_auth(&fx.f).await;

    let (_, unknown_code) =
        invoke_via_call_tool(&fx.f, &auth, "cma__get_api_v1_agents", json!({})).await;
    let outcome_401 = &unknown_code["result"]["structuredContent"]["nyxid_service_outcome"];
    assert_eq!(
        outcome_401,
        &json!({
            "stage": "downstream",
            "downstream_status": 401,
            "operation": "get_api_v1_agents",
            "connection_id": fx.connection_id,
        })
    );
    assert!(!outcome_401.to_string().contains("account_alice_secret_42"));

    let (_, html_502) =
        invoke_via_call_tool(&fx.f, &auth, "cma__get_api_v1_sandboxes", json!({})).await;
    let outcome_502 = &html_502["result"]["structuredContent"]["nyxid_service_outcome"];
    assert_eq!(
        outcome_502,
        &json!({
            "stage": "downstream",
            "downstream_status": 502,
            "operation": "get_api_v1_sandboxes",
            "connection_id": fx.connection_id,
        })
    );
}

#[tokio::test]
async fn multi_connection_attribution_keeps_each_cma_connection_id_distinct() {
    let f = Box::pin(orchestrator_fixture("outcome_multi_conn")).await;
    let server_a = MockServer::start().await;
    let server_b = MockServer::start().await;
    let (_, conn_a) =
        connect_synthetic_cma(&f.state, &f.owner, "cma_alpha", &server_a.uri(), true).await;
    let (_, conn_b) =
        connect_synthetic_cma(&f.state, &f.owner, "cma_beta", &server_b.uri(), true).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"items":["a"]}"#))
        .expect(1)
        .mount(&server_a)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes"))
        .respond_with(
            ResponseTemplate::new(401).set_body_json(json!({"code": "not_authenticated"})),
        )
        .expect(1)
        .mount(&server_b)
        .await;
    let auth = chat_auth(&f).await;

    let (_, res_a) =
        invoke_via_call_tool(&f, &auth, "cma_alpha__get_api_v1_agents", json!({})).await;
    let (_, res_b) =
        invoke_via_call_tool(&f, &auth, "cma_beta__get_api_v1_sandboxes", json!({})).await;

    assert_eq!(
        res_a["result"]["structuredContent"]["nyxid_service_outcome"],
        json!({
            "stage": "downstream",
            "downstream_status": 200,
            "operation": "get_api_v1_agents",
            "connection_id": conn_a,
        })
    );
    assert_eq!(
        res_b["result"]["structuredContent"]["nyxid_service_outcome"],
        json!({
            "stage": "downstream",
            "downstream_status": 401,
            "error_code": "not_authenticated",
            "operation": "get_api_v1_sandboxes",
            "connection_id": conn_b,
        })
    );

    let current = engine::get(&f.state.db, &f.owner, &f.row.id).await.unwrap();
    f.finish_turn(&current).await;
    let (_, messages) = engine::history_page(&f.state.db, &f.owner, &f.row.id, 20, None)
        .await
        .unwrap();
    let assistant_msg = messages
        .into_iter()
        .find(|m| m.role == "assistant")
        .expect("assistant message");
    assert_eq!(assistant_msg.activities.len(), 2);
    assert_eq!(
        assistant_msg.activities[0]
            .service_outcome
            .as_ref()
            .and_then(|o| o.connection_id.as_deref()),
        Some(conn_a.as_str())
    );
    assert_eq!(
        assistant_msg.activities[1]
            .service_outcome
            .as_ref()
            .and_then(|o| o.connection_id.as_deref()),
        Some(conn_b.as_str())
    );
    assert_eq!(
        assistant_msg.activities[1]
            .service_outcome
            .as_ref()
            .and_then(|o| o.downstream_status),
        Some(401)
    );
}

#[tokio::test]
async fn retained_large_result_preserves_outcome_across_parts_and_unavailable_fallback() {
    let fx = setup_cma_fixture("outcome_retained_large", false).await;
    let large_body = format!(
        "{{\"items\":[{}]}}",
        "\"item-payload-0123456789\",".repeat(600)
    );
    assert!(large_body.len() > crate::services::assistant_tool_result_service::BUDGET);
    Mock::given(method("GET"))
        .and(path("/api/v1/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_string(large_body.clone()))
        .expect(1)
        .mount(&fx.server)
        .await;
    let auth = chat_auth(&fx.f).await;

    let (_, part0_rpc) =
        invoke_via_call_tool(&fx.f, &auth, "cma__get_api_v1_agents", json!({})).await;
    assert_eq!(part0_rpc["result"]["isError"], false, "{part0_rpc}");
    assert!(
        part0_rpc["result"].to_string().len()
            <= crate::services::assistant_tool_result_service::BUDGET,
        "part 0 result with structuredContent must stay within 9,000-byte budget"
    );
    let expected_outcome = json!({
        "stage": "downstream",
        "downstream_status": 200,
        "operation": "get_api_v1_agents",
        "connection_id": fx.connection_id,
    });
    assert_eq!(
        part0_rpc["result"]["structuredContent"]["nyxid_service_outcome"],
        expected_outcome
    );

    let part0: Value =
        serde_json::from_str(part0_rpc["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let reference = part0["ref"].as_str().unwrap().to_owned();
    let total_parts = part0["parts"].as_u64().unwrap() as usize;
    assert!(total_parts >= 2, "expected multi-part retained result");

    // Verify stored AssistantToolResult carries service_outcome outside encrypted bytes.
    let stored_result =
        fx.f.state
            .db
            .collection::<crate::models::assistant_tool_result::AssistantToolResult>(
                crate::models::assistant_tool_result::COLLECTION_NAME,
            )
            .find_one(doc! { "_id": &reference })
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        serde_json::to_value(&stored_result.service_outcome).unwrap(),
        expected_outcome
    );

    // Read every remaining part via nyxid__read_tool_result and reassemble exact body.
    let mut reconstructed = part0["content"].as_str().unwrap().to_owned();
    for part_idx in 1..total_parts {
        let (_, part_rpc) = invoke_via_call_tool(
            &fx.f,
            &auth,
            crate::services::assistant_tool_result_service::TOOL_NAME,
            json!({ "ref": reference, "part": part_idx }),
        )
        .await;
        assert_eq!(part_rpc["result"]["isError"], false, "{part_rpc}");
        assert_eq!(
            part_rpc["result"]["structuredContent"]["nyxid_service_outcome"],
            expected_outcome
        );
        let part_json: Value =
            serde_json::from_str(part_rpc["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        reconstructed.push_str(part_json["content"].as_str().unwrap());
    }
    assert_eq!(reconstructed, large_body);

    // Retention-unavailable fallback (>8 MiB body) keeps wire status 200 and moves to response_body.
    let huge_content = vec![json!({
        "type": "text",
        "text": "x".repeat(crate::services::assistant_tool_result_service::MAX_BYTES + 64),
    })];
    let (_, _, fallback_outcome) = retained_results::project_with_outcome(
        &fx.f.state,
        &auth,
        huge_content,
        false,
        Some(crate::services::service_tool_outcome::build(
            crate::services::service_tool_outcome::ServiceToolStage::Downstream,
            Some(200),
            None,
            Some("get_api_v1_agents"),
            Some(fx.connection_id.clone()),
        )),
    )
    .await;
    assert_eq!(
        serde_json::to_value(fallback_outcome).unwrap(),
        json!({
            "stage": "response_body",
            "downstream_status": 200,
            "error_code": "result_retention_unavailable",
            "operation": "get_api_v1_agents",
            "connection_id": fx.connection_id,
        })
    );

    // Settlement + history reload keeps originating activity outcome.
    let current = engine::get(&fx.f.state.db, &fx.f.owner, &fx.f.row.id)
        .await
        .unwrap();
    fx.f.finish_turn(&current).await;
    let (_, messages) = engine::history_page(&fx.f.state.db, &fx.f.owner, &fx.f.row.id, 20, None)
        .await
        .unwrap();
    let assistant_msg = messages
        .into_iter()
        .find(|m| m.role == "assistant")
        .expect("assistant message");
    assert_eq!(
        serde_json::to_value(&assistant_msg.activities[0].service_outcome).unwrap(),
        expected_outcome
    );
}

#[tokio::test]
async fn digest_coexistence_and_retry_duplicate_invariants() {
    // 1. ToolResultDigest is identical with and without nyxid_service_outcome + coexistence with diagnostic
    let content = vec![json!({"type": "text", "text": "Error (503): unavailable"})];
    let outcome = crate::services::service_tool_outcome::build(
        crate::services::service_tool_outcome::ServiceToolStage::Downstream,
        Some(503),
        Some("temporarily_unavailable"),
        Some("get_api_v1_sandboxes"),
        Some("conn-503".into()),
    );
    let diagnostic = crate::services::invocation_diagnostic_service::IssuedHandle {
        handle: "nyx_diag_coexist".into(),
        expires_in: 60,
    };
    let (plain, plain_digest) = service_tool_result_payload(content.clone(), true, None, None);
    let (with_outcome, outcome_digest) =
        service_tool_result_payload(content.clone(), true, Some(&outcome), None);
    let (with_both, both_digest) =
        service_tool_result_payload(content, true, Some(&outcome), Some(&diagnostic));
    assert_eq!(plain_digest.0, outcome_digest.0);
    assert_eq!(plain_digest.0, both_digest.0);
    assert!(plain.get("structuredContent").is_none());
    assert_eq!(
        with_outcome["structuredContent"]["nyxid_service_outcome"]["downstream_status"],
        503
    );
    assert_eq!(
        with_both["structuredContent"]["nyxid_service_outcome"]["downstream_status"],
        503
    );
    assert_eq!(
        with_both["structuredContent"]["nyxid_invocation_diagnostic"]["handle"],
        "nyx_diag_coexist"
    );

    // 2. Retry duplicate refusal on a service tool emits policy_refusal in structuredContent and TurnActivity
    let fx = setup_cma_fixture("outcome_retry_duplicate", false).await;
    let auth = chat_auth(&fx.f).await;
    for (target, label) in [
        ("cma__get_api_v1_agents", "tool"),
        (programs::NAME, programs::NAME),
    ] {
        let params = json!({
            "name": "nyx__call_tool",
            "arguments": {
                "tool_name": target,
                "arguments_json": "{}",
            }
        });
        let digest = chat_activity_digest(&params);
        let request = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: Some(params.clone()),
        };
        let resp = refuse_retry_duplicate(
            &fx.f.state,
            &auth,
            auth.chat.as_ref().unwrap(),
            &request,
            &params,
            &digest,
            None,
        )
        .await;
        let body: Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), 16384).await.unwrap()).unwrap();
        assert_eq!(
            body["result"]["structuredContent"]["nyxid_service_outcome"],
            json!({
                "stage": "policy_refusal",
                "error_code": "retry_duplicate_action",
            })
        );
        let activity = last_active_activity_json(&fx.f).await;
        assert_eq!(activity["label"], label);
        assert_eq!(
            activity["service_outcome"],
            json!({
                "stage": "policy_refusal",
                "error_code": "retry_duplicate_action",
            })
        );
    }
}

#[tokio::test]
async fn redaction_and_connection_id_boundaries_for_guests_scoped_chat_and_non_chat() {
    // 1. Non-chat MCP caller receives byte-identical result with NO structuredContent
    let fx = setup_cma_fixture("outcome_boundaries", false).await;
    let generic_conn =
        connect_generic_proxy(&fx.f.state, &fx.f.owner, "cma_raw", &fx.server.uri()).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"items":[]}"#))
        .expect(3)
        .mount(&fx.server)
        .await;

    let mut non_chat_auth = McpAuthContext::user(fx.f.owner.clone(), AuthMethod::AccessToken);
    non_chat_auth.scope = "proxy".into();
    let (_, non_chat_body) =
        invoke_mcp(&fx.f, &non_chat_auth, "cma__get_api_v1_agents", json!({})).await;
    assert_eq!(
        non_chat_body,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "content": [{ "type": "text", "text": r#"{"items":[]}"# }],
                "isError": false,
            }
        })
    );
    assert!(non_chat_body["result"].get("structuredContent").is_none());

    // 2. Redaction check: credentials, arguments, generic-proxy path never enter outcome or TurnActivity
    let owner_auth = chat_auth(&fx.f).await;
    let (_, generic_resp) = invoke_via_call_tool(
        &fx.f,
        &owner_auth,
        "cma_raw__request",
        json!({ "method": "GET", "path": "/api/v1/agents?secret_query=top-secret-arg" }),
    )
    .await;
    let generic_outcome = &generic_resp["result"]["structuredContent"]["nyxid_service_outcome"];
    let generic_activity = last_active_activity_json(&fx.f).await;
    for serialized in [generic_outcome.to_string(), generic_activity.to_string()] {
        assert!(!serialized.contains("generic-secret-token-do-not-leak"));
        assert!(!serialized.contains("cma-secret-bearer-token-do-not-leak"));
        assert!(!serialized.contains("top-secret-arg"));
        assert!(!serialized.contains("/api/v1/agents"));
    }
    assert_eq!(generic_outcome["connection_id"], generic_conn);

    // 3. Personal channel guest: omits connection_id from BOTH structuredContent and TurnActivity
    let fx_guest = setup_cma_fixture("outcome_personal_guest", true).await;
    fx_guest
        .f
        .state
        .db
        .collection::<bson::Document>(crate::models::api_key::COLLECTION_NAME)
        .update_one(
            doc! { "_id": &fx_guest.f.row.credential_api_key_id },
            doc! { "$set": { "allowed_service_ids": [&fx_guest.connection_id] } },
        )
        .await
        .unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"items":[]}"#))
        .expect(1)
        .mount(&fx_guest.server)
        .await;
    let mut personal_guest_auth = chat_auth(&fx_guest.f).await;
    personal_guest_auth.allowed_service_ids = vec![fx_guest.connection_id.clone()];
    personal_guest_auth.chat.as_mut().unwrap().guest = true;
    let (_, pg_resp) = invoke_via_call_tool(
        &fx_guest.f,
        &personal_guest_auth,
        "cma__get_api_v1_agents",
        json!({}),
    )
    .await;
    let pg_outcome = &pg_resp["result"]["structuredContent"]["nyxid_service_outcome"];
    assert_eq!(pg_outcome["stage"], "downstream", "{pg_resp}");
    assert_eq!(pg_outcome["downstream_status"], 200);
    assert!(
        pg_outcome.get("connection_id").is_none(),
        "personal guest structuredContent must omit connection_id: {pg_outcome}"
    );
    let pg_activity = last_active_activity_json(&fx_guest.f).await;
    assert!(
        pg_activity["service_outcome"]
            .get("connection_id")
            .is_none(),
        "personal guest TurnActivity must omit connection_id: {pg_activity}"
    );

    // 4. Real organization channel guest (org_agent_access.channel().execution().guest == true)
    //    AND hosted channel guest (channel_guest.is_some()): omit connection_id from BOTH
    //    structuredContent.nyxid_service_outcome and stored TurnActivity.service_outcome.
    let mut org_fx =
        crate::services::org_channel_service::tests::Fixture::new("outcome_org_guest").await;
    let org_server = MockServer::start().await;
    let (_, org_cma_conn) = connect_synthetic_cma(
        &org_fx.org.state,
        &org_fx.org.org,
        "cma",
        &org_server.uri(),
        true,
    )
    .await;
    org_fx.wallet().await;
    org_fx
        .org
        .state
        .db
        .collection::<bson::Document>("assistant_agents")
        .update_one(
            doc! { "_id": &org_fx.agent.id },
            doc! { "$set": { "grants.service_ids": [&org_cma_conn] } },
        )
        .await
        .unwrap();
    org_fx.guests(vec![org_cma_conn.clone()]).await;
    let org_origin = org_fx.guest("visitor").await;
    let org_access = crate::services::org_channel_service::validate(
        &org_fx.org.state.db,
        &org_origin,
        &org_fx.org.org,
        &org_fx.agent.id,
    )
    .await
    .unwrap();
    let mut org_channel_guest_auth = chat_auth(&fx_guest.f).await;
    org_channel_guest_auth.allowed_service_ids = vec![org_cma_conn.clone()];
    org_channel_guest_auth.org_agent_access = Some(org_access.clone());
    org_channel_guest_auth
        .chat
        .as_mut()
        .unwrap()
        .org_agent_access = Some(org_access);
    // Even if chat.guest were false, org_agent_access.channel().execution().guest alone triggers the guest boundary.
    org_channel_guest_auth.chat.as_mut().unwrap().guest = false;
    assert!(is_guest_chat(&org_channel_guest_auth));
    org_channel_guest_auth.chat.as_mut().unwrap().guest = true;
    assert!(
        org_channel_guest_auth
            .chat
            .as_ref()
            .unwrap()
            .is_org_channel_guest()
    );
    assert!(is_guest_chat(&org_channel_guest_auth));
    // Even for an org-allowed connection, visible_connection_id_for_chat returns None for org channel guests.
    let org_catalog = mcp_service::load_operation_catalog(
        &org_fx.org.state.db,
        org_fx.org.state.node_ws_manager.as_ref(),
        &org_fx.org.org,
        mcp_node_scope(&org_channel_guest_auth),
        mcp_service_scope(&org_channel_guest_auth),
    )
    .await
    .unwrap();
    let org_service = org_catalog
        .services
        .iter()
        .find(|s| s.service_id == org_cma_conn)
        .expect("org guest allowed cma connection");
    assert_eq!(
        visible_connection_id_for_chat(&org_fx.org.state, &org_channel_guest_auth, org_service)
            .await,
        None,
        "org channel guest must never receive connection_id even for an allowed org connection"
    );
    let (_, ocg_resp) = invoke_via_call_tool(
        &fx_guest.f,
        &org_channel_guest_auth,
        "cma__get_api_v1_agents",
        json!({}),
    )
    .await;
    let ocg_outcome = &ocg_resp["result"]["structuredContent"]["nyxid_service_outcome"];
    assert!(
        ocg_outcome.get("connection_id").is_none(),
        "real org channel guest structuredContent must omit connection_id: {ocg_outcome}"
    );
    let ocg_activity = last_active_activity_json(&fx_guest.f).await;
    assert!(
        ocg_activity["service_outcome"]
            .get("connection_id")
            .is_none(),
        "real org channel guest TurnActivity must omit connection_id: {ocg_activity}"
    );

    let mut org_guest_auth = chat_auth(&fx_guest.f).await;
    org_guest_auth.chat.as_mut().unwrap().channel_guest =
        Some(crate::models::channel_guest_access::GuestTurn {
            bot_id: "bot-1".into(),
            binding_id: "bind-1".into(),
            platform: "telegram".into(),
            conversation_id: fx_guest.f.row.id.clone(),
            source_event_id: "evt-1".into(),
            actor: crate::models::channel_guest_access::GuestActor {
                id: "guest-1".into(),
                assurance: crate::models::channel_guest_access::GuestAssurance::ProviderVerified,
            },
            audience: crate::models::channel_guest_access::AnswerAudience::Private,
            shared_room_verified: false,
            policy_revision: 1,
            activation_epoch: 1,
            bot_revision: 1,
            meta_grant_id: None,
            hosted_assignment: None,
        });
    assert!(is_guest_chat(&org_guest_auth));
    let (_, og_resp) = invoke_via_call_tool(
        &fx_guest.f,
        &org_guest_auth,
        "cma__get_api_v1_agents",
        json!({}),
    )
    .await;
    let og_outcome = &og_resp["result"]["structuredContent"]["nyxid_service_outcome"];
    assert_eq!(og_outcome["stage"], "policy_refusal", "{og_resp}");
    assert!(
        og_outcome.get("connection_id").is_none(),
        "org channel guest structuredContent must omit connection_id: {og_outcome}"
    );
    let og_activity = last_active_activity_json(&fx_guest.f).await;
    assert!(
        og_activity["service_outcome"]
            .get("connection_id")
            .is_none(),
        "org channel guest TurnActivity must omit connection_id: {og_activity}"
    );
    org_fx.org.state.db.drop().await.unwrap();

    // 5. Non-guest chat visibility boundary matches nyx__search_tools:
    //    when assistant_operation_scopes hides all endpoints of a service,
    //    nyx__search_tools hides its service_id AND outcome omits connection_id.
    let mut hidden_scope_auth = chat_auth(&fx.f).await;
    hidden_scope_auth.assistant_operation_scopes.insert(
        fx.connection_id.clone(),
        crate::models::agent_operation_scope::AgentOperationScope {
            revision: 1,
            catalog_service_id: Some(fx.catalog_id.clone()),
            operations: vec![],
        },
    );
    let (_, search_hidden) = invoke_mcp(
        &fx.f,
        &hidden_scope_auth,
        "nyx__search_tools",
        json!({ "query": "cma" }),
    )
    .await;
    assert!(
        !search_hidden["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(&fx.connection_id),
        "nyx__search_tools must hide connection when all endpoints are scoped out: {search_hidden}"
    );
    let (_, hidden_call) = invoke_via_call_tool(
        &fx.f,
        &hidden_scope_auth,
        "cma__get_api_v1_agents",
        json!({}),
    )
    .await;
    let hidden_outcome = &hidden_call["result"]["structuredContent"]["nyxid_service_outcome"];
    assert_eq!(hidden_outcome["stage"], "policy_refusal", "{hidden_call}");
    assert!(
        hidden_outcome.get("connection_id").is_none(),
        "hidden connection must omit connection_id to match nyx__search_tools: {hidden_outcome}"
    );

    //    Conversely, when nyx__search_tools shows the connection's id, outcome includes the same id.
    let (_, search_visible) = invoke_mcp(
        &fx.f,
        &owner_auth,
        "nyx__search_tools",
        json!({ "query": "cma" }),
    )
    .await;
    assert!(
        search_visible["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(&fx.connection_id),
        "nyx__search_tools should show visible connection: {search_visible}"
    );
    let (_, visible_call) =
        invoke_via_call_tool(&fx.f, &owner_auth, "cma__get_api_v1_agents", json!({})).await;
    assert_eq!(
        visible_call["result"]["structuredContent"]["nyxid_service_outcome"]["connection_id"],
        fx.connection_id
    );
}

#[tokio::test]
async fn rolling_upgrade_bson_compat_and_settlement_does_not_invent_running_outcome() {
    use crate::models::{
        assistant_conversation::{ServiceToolOutcome, TurnActivity},
        assistant_tool_result::AssistantToolResult,
    };

    // 1. Legacy TurnActivity BSON without service_outcome deserializes as None
    let legacy_activity = doc! {
        "id": "act-legacy",
        "label": "cma__get_api_v1_agents",
        "status": "completed",
        "started_at": bson::DateTime::now(),
        "ended_at": bson::DateTime::now(),
    };
    let parsed_activity: TurnActivity = bson::from_document(legacy_activity).unwrap();
    assert!(parsed_activity.service_outcome.is_none());

    // 2. New TurnActivity BSON with service_outcome is ignored by a legacy reader struct
    #[derive(serde::Deserialize)]
    struct LegacyTurnActivity {
        id: String,
        label: String,
        status: String,
    }
    let mut new_activity = parsed_activity.clone();
    new_activity.service_outcome = Some(ServiceToolOutcome {
        stage: "downstream".into(),
        downstream_status: Some(200),
        error_code: None,
        operation: Some("get_api_v1_agents".into()),
        connection_id: Some("conn-1".into()),
    });
    let new_doc = bson::to_document(&new_activity).unwrap();
    let legacy_read: LegacyTurnActivity = bson::from_document(new_doc).unwrap();
    assert_eq!(legacy_read.id, "act-legacy");
    assert_eq!(legacy_read.label, "cma__get_api_v1_agents");
    assert_eq!(legacy_read.status, "completed");

    // 3. Legacy AssistantToolResult BSON without service_outcome deserializes as None
    let legacy_result = doc! {
        "_id": Uuid::new_v4().to_string(),
        "version": 1i32,
        "user_id": "u1",
        "actor_id": "u1",
        "conversation_id": "c1",
        "turn_id": "t1",
        "api_key_id": "k1",
        "key_authority_fence": 0i64,
        "agent_id": "a1",
        "guest": false,
        "size": 10i64,
        "boundaries": [0i64, 10i64],
        "data_encrypted": bson::Binary { subtype: bson::spec::BinarySubtype::Generic, bytes: vec![1, 2, 3] },
        "expires_at": bson::DateTime::now(),
    };
    let parsed_result: AssistantToolResult = bson::from_document(legacy_result).unwrap();
    assert!(parsed_result.service_outcome.is_none());

    // 4. Settling a turn while an activity is still "running" must NOT invent a service_outcome
    let f = Box::pin(orchestrator_fixture("outcome_settle_running")).await;
    let turn_id = f.row.active_turn.as_ref().unwrap().turn_id.clone();
    engine::activity_started_with_identity(
        &f.state.db,
        &f.owner,
        &f.row.id,
        &turn_id,
        "cma__get_api_v1_agents",
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    let current = engine::get(&f.state.db, &f.owner, &f.row.id).await.unwrap();
    f.finish_turn(&current).await;
    let (_, messages) = engine::history_page(&f.state.db, &f.owner, &f.row.id, 20, None)
        .await
        .unwrap();
    let assistant_msg = messages
        .into_iter()
        .find(|m| m.role == "assistant")
        .expect("assistant message");
    assert_eq!(assistant_msg.activities.len(), 1);
    assert!(
        assistant_msg.activities[0].service_outcome.is_none(),
        "settlement must not invent service_outcome for still-running activity: {:?}",
        assistant_msg.activities[0].service_outcome
    );
}

mod provider_connection {
    use super::*;
    use crate::models::{
        provider_config,
        service_provider_requirement::{self, ServiceProviderRequirement},
        user_api_key, user_provider_token,
    };
    use crate::services::connection_expiry_service::{
        ConnectionExpiryNotifier, tests::insert_legacy_refresh_fixture,
    };

    struct ProviderFixture {
        f: Fixture,
        auth: McpAuthContext,
        upstream: MockServer,
        oauth: MockServer,
        key_id: String,
        token_id: String,
        provider_id: String,
    }

    impl ProviderFixture {
        async fn new(name: &str) -> Self {
            let f = Box::pin(orchestrator_fixture(name)).await;
            let db = &f.state.db;
            let upstream = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/status/widget"))
                .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"ok":true}"#))
                .mount(&upstream)
                .await;
            let oauth = MockServer::start().await;
            let (_, key, token) = insert_legacy_refresh_fixture(
                db,
                &format!("{}/token", oauth.uri()),
                f.owner.clone(),
            )
            .await;
            let mut service = crate::test_utils::test_auto_connected_catalog_service();
            service.slug = "inventory".into();
            service.base_url = upstream.uri();
            service.service_category = "internal".into();
            db.collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
                .insert_one(&service)
                .await
                .unwrap();

            let mut endpoint = crate::test_utils::test_service_endpoint(
                &service.id,
                "status",
                "GET",
                "/status/{id}",
            );
            endpoint.risk = Some(EndpointRisk::Read);
            endpoint.parameters =
                Some(json!([{"name":"id","in":"path","required":true,"schema":{"type":"string"}}]));
            db.collection::<ServiceEndpoint>(service_endpoint::COLLECTION_NAME)
                .insert_one(endpoint)
                .await
                .unwrap();
            let requirements = db.collection::<ServiceProviderRequirement>(
                service_provider_requirement::COLLECTION_NAME,
            );
            let now = chrono::Utc::now();
            requirements
                .insert_one(ServiceProviderRequirement {
                    id: Uuid::new_v4().to_string(),
                    service_id: service.id.clone(),
                    provider_config_id: token.provider_config_id.clone(),
                    required: true,
                    scopes: None,
                    injection_method: "bearer".into(),
                    injection_key: None,
                    created_at: now,
                    updated_at: now,
                })
                .await
                .unwrap();

            let auth = chat_auth(&f).await;
            Self {
                f,
                auth,
                upstream,
                oauth,
                key_id: key.id,
                token_id: token.id,
                provider_id: token.provider_config_id,
            }
        }

        fn tokens(&self) -> mongodb::Collection<bson::Document> {
            self.f
                .state
                .db
                .collection(user_provider_token::COLLECTION_NAME)
        }

        async fn set_token(&self, fields: bson::Document) {
            self.tokens()
                .update_one(doc! {"_id":&self.token_id}, doc! {"$set":fields})
                .await
                .unwrap();
        }

        async fn reply(&self, status: u16, reason: &str) {
            Mock::given(method("POST"))
                .and(path("/token"))
                .respond_with(ResponseTemplate::new(status).set_body_json(json!({
                    "error": reason, "error_description":"private-provider-detail invalid_grant"
                })))
                .mount(&self.oauth)
                .await;
        }

        async fn check(&self, args: Value, text: &str, failure: Option<(&str, &str)>) {
            let (http_status, body) = Box::pin(invoke_via_call_tool(
                &self.f,
                &self.auth,
                "inventory__status",
                args,
            ))
            .await;
            assert_eq!(http_status, StatusCode::OK);
            let serialized = body.to_string();
            for private in [
                "existing-access",
                "refreshed-access",
                "existing-refresh",
                "test-client-secret",
                "private-provider-detail",
            ] {
                assert!(!serialized.contains(private));
            }
            let result = &body["result"];
            assert_eq!(result["content"][0]["text"], text);
            assert_eq!(result["isError"], failure.is_some());
            let expected = match failure {
                Some((stage, code)) => {
                    json!({"stage":stage, "error_code":code, "operation":"status"})
                }
                None => {
                    json!({"stage":"downstream", "downstream_status":200, "operation":"status"})
                }
            };
            assert_eq!(
                result["structuredContent"]["nyxid_service_outcome"],
                expected
            );
            assert_eq!(
                last_active_activity_json(&self.f).await["service_outcome"],
                expected
            );

            if failure.is_some() {
                assert!(self.upstream.received_requests().await.unwrap().is_empty());
            }
        }

        async fn unsent(&self, text: &str, stage: &str, code: &str) {
            self.check(
                json!({"id":"widget"}),
                &format!("Tool execution failed: {text}"),
                Some((stage, code)),
            )
            .await;
        }

        async fn check_refresh(&self, status: u16, reason: &str, text: &str, code: &str) {
            self.set_token(doc! {"status":"expired"}).await;
            self.reply(status, reason).await;
            self.unsent(text, "transport_unreachable", code).await;
            assert_eq!(self.oauth.received_requests().await.unwrap().len(), 1);
            assert!(
                self.tokens()
                    .find_one(doc! {"_id":&self.token_id,"status":"expired"})
                    .await
                    .unwrap()
                    .is_some()
            );
            assert!(
                self.f
                    .state
                    .db
                    .collection::<bson::Document>(user_api_key::COLLECTION_NAME)
                    .find_one(doc! {"_id":&self.key_id,"status":"active"})
                    .await
                    .unwrap()
                    .is_some()
            );
        }
    }

    #[tokio::test]
    async fn program_missing_provider_releases_change() {
        let fx = Box::pin(ProviderFixture::new("program_provider")).await;
        let f = &fx.f;
        let service = f
            .state
            .db
            .collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
            .find_one(doc! {"slug":"inventory"})
            .await
            .unwrap()
            .unwrap();
        f.state
            .db
            .collection(service_endpoint::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_service_endpoint(
                &service.id,
                "update",
                "POST",
                "/update",
            ))
            .await
            .unwrap();
        let token = fx
            .tokens()
            .find_one_and_delete(doc! {"_id":&fx.token_id})
            .await
            .unwrap()
            .unwrap();
        let key = programs_tests::autopilot(f).await;
        let args = programs_tests::caught_refusal(f, &key, "inventory__update", json!({})).await;
        assert!(fx.upstream.received_requests().await.unwrap().is_empty());
        fx.tokens().insert_one(token).await.unwrap();
        fx.set_token(doc! {"expires_at":null}).await;
        Mock::given(method("POST"))
            .and(path("/update"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
            .expect(1)
            .mount(&fx.upstream)
            .await;
        programs_tests::repaired(f, &key, args).await;
    }

    #[tokio::test]
    async fn missing_required_and_optional() {
        let fx = Box::pin(ProviderFixture::new("chat_provider_missing")).await;
        fx.tokens()
            .delete_one(doc! {"_id":&fx.token_id})
            .await
            .unwrap();
        fx.unsent(
            "Provider 'Test Provider' is not connected. Connect it before trying again.",
            "connection_unavailable",
            "provider_connection_required",
        )
        .await;
        fx.f.state
            .db
            .collection::<ServiceProviderRequirement>(service_provider_requirement::COLLECTION_NAME)
            .update_one(doc! {"required":true}, doc! {"$set":{"required":false}})
            .await
            .unwrap();
        fx.check(json!({"id":"widget"}), r#"{"ok":true}"#, None)
            .await;
        let requests = fx.upstream.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(!requests[0].headers.contains_key("authorization"));
    }

    #[tokio::test]
    async fn ended_grant_and_persisted_terminal_states() {
        let fx = Box::pin(ProviderFixture::new("chat_provider_ended")).await;
        fx.reply(400, "invalid_grant").await;
        let text = "The connection to 'Test Provider' has ended. Reconnect it before trying again.";
        fx.unsent(text, "connection_unavailable", "provider_connection_ended")
            .await;
        assert!(
            fx.tokens()
                .find_one(doc! {"_id":&fx.token_id,"status":"refresh_failed"})
                .await
                .unwrap()
                .is_some()
        );
        fx.unsent(text, "connection_unavailable", "provider_connection_ended")
            .await;
        fx.set_token(doc! {"status":"revoked"}).await;
        fx.unsent(text, "connection_unavailable", "provider_connection_ended")
            .await;
        fx.set_token(doc! {"status":"expired","refresh_token_encrypted":null})
            .await;
        fx.unsent(text, "connection_unavailable", "provider_connection_ended")
            .await;
        assert_eq!(fx.oauth.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn managed_apex_legacy_token_requires_a_new_sign_in() {
        let fx = Box::pin(ProviderFixture::new("chat_provider_apex")).await;
        fx.set_token(doc! {"expires_at":null}).await;
        fx.f.state
            .db
            .collection::<bson::Document>(provider_config::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&fx.provider_id},
                doc! {"$set":{
                    "name":" \tManaged\n APEX  ",
                    "apex_profile":{"environment":"sandbox","resources":[]}
                }},
            )
            .await
            .unwrap();
        fx.unsent(
            "The connection to 'Managed APEX' has ended. Reconnect it before trying again.",
            "connection_unavailable",
            "provider_connection_ended",
        )
        .await;
        assert!(fx.oauth.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn missing_catalog_row_omits_the_name_and_configuration_id() {
        let fx = Box::pin(ProviderFixture::new("chat_provider_no_catalog")).await;
        fx.f.state
            .db
            .collection::<bson::Document>(provider_config::COLLECTION_NAME)
            .delete_one(doc! {"_id":&fx.provider_id})
            .await
            .unwrap();
        fx.unsent(
            "The required provider connection could not be checked. The request was not sent.",
            "transport_unreachable",
            "provider_connection_check_failed",
        )
        .await;
    }

    #[tokio::test]
    async fn json_refresh_refusal_without_an_oauth_code_notifies_once() {
        use std::sync::Arc;
        use tokio::time::{Duration, timeout};
        let mut fx = Box::pin(ProviderFixture::new("chat_provider_refusal")).await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        fx.f.state.connection_expiry_notifier =
            Arc::new(ConnectionExpiryNotifier::with_test_delivery(
                Arc::new(crate::test_utils::test_app_config()),
                tx,
            ));
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "status":400, "message":"Invalid refresh token"
            })))
            .mount(&fx.oauth)
            .await;
        for _ in 0..2 {
            fx.unsent(
                "The connection to 'Test Provider' has ended. Reconnect it before trying again.",
                "connection_unavailable",
                "provider_connection_ended",
            )
            .await;
        }
        assert!(
            fx.tokens()
                .find_one(doc! {"_id":&fx.token_id,"status":"refresh_failed"})
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            fx.f.state
                .db
                .collection::<bson::Document>(user_api_key::COLLECTION_NAME)
                .find_one(doc! {"_id":&fx.key_id,"status":"refresh_failed"})
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(fx.oauth.received_requests().await.unwrap().len(), 1);
        let notice = timeout(Duration::from_secs(3), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(notice.api_key_id, fx.key_id);
        assert!(
            timeout(Duration::from_millis(100), rx.recv())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn temporary_refresh_failure_keeps_the_grant_for_retry() {
        let fx = Box::pin(ProviderFixture::new("chat_provider_temporary")).await;
        fx.check_refresh(
            503,
            "invalid_grant",
            "Provider 'Test Provider' is temporarily unavailable. Try again later.",
            "provider_temporarily_unavailable",
        )
        .await;
        fx.oauth.reset().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"access_token":"refreshed-access","expires_in":3600})),
            )
            .mount(&fx.oauth)
            .await;
        fx.check(json!({"id":"widget"}), r#"{"ok":true}"#, None)
            .await;
        let requests = fx.upstream.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0]
                .headers
                .get("authorization")
                .is_some_and(|v| v == "Bearer refreshed-access")
        );
    }

    #[tokio::test]
    async fn unknown_refresh_or_unreadable_token_never_suggests_reconnecting() {
        let fx = Box::pin(ProviderFixture::new("chat_provider_unknown")).await;
        let text =
            "The connection to 'Test Provider' could not be checked. The request was not sent.";
        fx.check_refresh(
            400,
            "invalid_client",
            text,
            "provider_connection_check_failed",
        )
        .await;
        fx.set_token(doc! {"status":"active","expires_at":null,"access_token_encrypted":null})
            .await;
        fx.unsent(
            text,
            "transport_unreachable",
            "provider_connection_check_failed",
        )
        .await;
    }

    #[tokio::test]
    async fn connected_with_valid_and_invalid_arguments() {
        let fx = Box::pin(ProviderFixture::new("chat_provider_active")).await;
        fx.set_token(doc! {"expires_at":null}).await;
        fx.check(
            json!({}),
            concat!(
                "Invalid tool arguments: Bad request: Endpoint status ",
                "is missing required path parameter(s): id"
            ),
            Some(("invalid_request", "invalid_tool_arguments")),
        )
        .await;
        fx.check(json!({"id":"widget"}), r#"{"ok":true}"#, None)
            .await;
        assert!(fx.oauth.received_requests().await.unwrap().is_empty());
        let requests = fx.upstream.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0]
                .headers
                .get("authorization")
                .is_some_and(|v| v == "Bearer existing-access")
        );
    }
}

#[tokio::test]
async fn recorded_service_answers_keep_the_original_wire_bytes() {
    let fx = setup_cma_fixture("recorded_answers", false).await;
    let mut auth = McpAuthContext::user(fx.f.owner.clone(), AuthMethod::AccessToken);
    auth.scope = "proxy".into();
    let name = "cma__get_api_v1_agents";
    let long = "🦀".repeat(5000);
    for (mime, text) in [
        ("application/json", "42"),
        ("application/json", r#"{"items":[1]}"#),
        (
            "application/json",
            r#"{"unfamiliar":7,"trace":"provider","receipt":"ok","nyxid_invocation_diagnostic":1,"isError":true}"#,
        ),
        ("text/plain", "  plain\r\ntext\n "),
        ("image/gif", "GIF89a"),
        ("text/plain", long.as_str()),
    ] {
        let _guard = Mock::given(method("GET"))
            .and(path("/api/v1/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(text, mime))
            .expect(3)
            .mount_as_scoped(&fx.server)
            .await;
        for params in [
            json!({"name":name,"arguments":{}}),
            json!({"name":"nyx__call_tool","arguments":{"tool_name":name,"arguments_json":"{}"}}),
        ] {
            let request = JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(json!(1)),
                method: "tools/call".into(),
                params: Some(params),
            };
            let reply = Box::pin(handle_tools_call(
                &fx.f.state,
                &auth,
                None,
                &request,
                false,
                crate::services::billing::route_inventory::internal_node_dispatch_permit(),
            ))
            .await;
            assert_eq!(reply.status(), StatusCode::OK);
            let bytes = to_bytes(reply.into_body(), 30_000).await.unwrap();
            let wire = std::str::from_utf8(&bytes).unwrap();
            assert_eq!(
                wire,
                if mime == "image/gif" {
                    r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"The tool returned an image (image/gif, 6 bytes)."},{"type":"image","data":"R0lGODlh","mimeType":"image/gif"}],"isError":false}}"#.to_owned()
                } else {
                    format!(
                        r#"{{"jsonrpc":"2.0","id":1,"result":{{"content":[{{"type":"text","text":{}}}],"isError":false}}}}"#,
                        json!(text)
                    )
                }
            );
        }
        let result = program_call(&fx.f, &auth, name, "{}").await;
        let expected = match mime {
            "image/gif" => json!([
                {"type":"text","text":"The tool returned an image (image/gif, 6 bytes)."},
                {"type":"image","data":"R0lGODlh","mimeType":"image/gif"}
            ]),
            "application/json" => serde_json::from_str(text).unwrap(),
            _ => json!(text),
        };
        let bytes = if mime == "image/gif" {
            expected.to_string().len()
        } else {
            text.len()
        };
        assert_eq!(result.program_answer(), Some((bytes, Ok(expected))));
    }
}

pub(crate) enum Handler {
    Direct,
    Wrapped,
    Program,
    Runner,
}

pub(crate) async fn paid_call(f: &Fixture, handler: Handler, args: Value) {
    let auth = chat_auth(f).await;
    let name = "managed-policy__complete";
    let body = match handler {
        Handler::Direct => invoke_mcp(f, &auth, name, args).await.1,
        Handler::Wrapped => invoke_via_call_tool(f, &auth, name, args).await.1,
        Handler::Runner => {
            programs_tests::enable(f).await;
            let key = programs_tests::chat_key(f).await;
            let source = format!("return await nyx.managed_policy.complete({args})");
            let args = json!({"code":source});
            let first = Box::pin(programs_tests::run(f, &key, args.clone(), false)).await;
            assert_eq!(first["status"], "done", "{first}");
            assert_eq!(first["changes"], 1);
            let repeated = Box::pin(programs_tests::run(f, &key, args, true)).await;
            assert_eq!(repeated["run"], first["run"]);
            assert_eq!(repeated["repeated"], true);
            assert_eq!(repeated["value"], first["value"]);
            return;
        }
        Handler::Program => {
            let call = program_call(f, &auth, name, &args.to_string()).await;
            assert!(
                matches!(call.disposition, program::Disposition::Answer),
                "{call:?}"
            );
            return;
        }
    };
    assert_eq!(body["result"]["isError"], false, "{body}");
}

async fn program_call(
    f: &Fixture,
    auth: &McpAuthContext,
    name: &str,
    args: &str,
) -> program::ServiceToolResult {
    program::call(
        &f.state,
        auth,
        None,
        crate::services::billing::route_inventory::internal_node_dispatch_permit(),
        name,
        args,
    )
    .await
}

#[tokio::test]
async fn program_observes_public_failures_and_no_partial_answers() {
    let fx = setup_cma_fixture("program_limits", false).await;
    let auth = chat_auth(&fx.f).await;
    let name = "cma__get_api_v1_agents";
    for (count, size) in [(1, 1_048_576), (2, 1_048_577)] {
        let text = "🦀".repeat(262144) + if size == 1_048_576 { "" } else { " " };
        let _guard = Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string(text.clone()))
            .expect(1)
            .mount_as_scoped(&fx.server)
            .await;
        let result = program_call(&fx.f, &auth, name, "{}").await;
        assert!(matches!(result.disposition, program::Disposition::Answer));
        assert!(result.effects.unwrap().read_only);
        assert_eq!(result.content[0]["text"], text);
        let expected = if size == 1_048_576 {
            Ok(Value::String(text))
        } else {
            Err(json!({"code":"answer_too_large","max_bytes":1048576}))
        };
        assert_eq!(result.program_answer(), Some((size, expected)));
        assert!(matches!(result.disposition, program::Disposition::Answer));
        assert_eq!(fx.server.received_requests().await.unwrap().len(), count);
    }
    for status in [409, 408, 503] {
        let _guard = Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(status).set_body_string("refused"))
            .expect(3)
            .mount_as_scoped(&fx.server)
            .await;
        let (http, direct) = invoke_mcp(&fx.f, &auth, name, json!({})).await;
        assert_eq!(http, StatusCode::OK);
        assert_eq!(direct["result"]["isError"], true);
        let activity = last_active_activity_json(&fx.f).await;
        let (_, wrapped) = invoke_via_call_tool(&fx.f, &auth, name, json!({})).await;
        let message = format!("Error ({status}): refused");
        assert_eq!(direct["result"]["content"][0]["text"], message);
        assert_eq!(wrapped["result"]["content"][0]["text"], message);
        let wrapped_activity = last_active_activity_json(&fx.f).await;
        let result = program_call(&fx.f, &auth, name, "{}").await;
        let program_activity = last_active_activity_json(&fx.f).await;
        assert_eq!(activity["status"], "error");
        assert_eq!(result.message.as_deref(), Some(message.as_str()));
        for field in [
            "status",
            "failure",
            "service_outcome",
            "business_identity",
            "label",
        ] {
            assert_eq!(activity[field], wrapped_activity[field]);
            assert_eq!(activity[field], program_activity[field]);
        }
        assert_eq!(activity["service_outcome"]["downstream_status"], status);
        if status == 409 {
            assert!(matches!(
                result.disposition,
                program::Disposition::ToolError
            ));
            assert_eq!(
                result.program_answer(),
                Some((
                    message.len(),
                    Err(json!({"code":"tool_error","value":message}))
                ))
            );
        } else {
            assert!(matches!(result.disposition, program::Disposition::Failed));
            assert_eq!(
                result.program_answer(),
                Some((0, Err(json!({"code":"call_failed"}))))
            );
        }
    }
    assert_eq!(
        fx.f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_tool_result::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn program_refuses_control_tools_and_unbound_calls_before_dispatch() {
    let fx = setup_cma_fixture("program_names", false).await;
    let auth = chat_auth(&fx.f).await;
    for name in [
        "nyx__run_code",
        "nyx__call_tool",
        "nyx__search_tools",
        "nyxid__list_pending_approvals",
        "nyx__request_approval",
        "nyx__ssh_exec",
        "nyx__machine_list",
        "nyxid__read_tool_result",
        "missing__operation",
    ] {
        let result = program_call(&fx.f, &auth, name, "{}").await;
        assert!(
            matches!(result.disposition, program::Disposition::NotSent),
            "{name}"
        );
        assert!(result.program_answer().is_none());
    }
    let invalid = program_call(&fx.f, &auth, "cma__get_api_v1_agents", "{").await;
    assert!(matches!(invalid.disposition, program::Disposition::NotSent));
    let forged = program_call(
        &fx.f,
        &auth,
        "cma__get_api_v1_agents",
        r#"{"acknowledgement_id":"program-input"}"#,
    )
    .await;
    assert!(matches!(forged.disposition, program::Disposition::NotSent));
    let mut scoped = auth.clone();
    scoped.chat = None;
    scoped.allow_all_services = false;
    scoped.allowed_service_ids.clear();
    let hidden = program_call(&fx.f, &scoped, "cma__get_api_v1_agents", "{}").await;
    assert!(matches!(hidden.disposition, program::Disposition::NotSent));
    auth.connection_cancellation.cancel();
    let cancelled = program_call(&fx.f, &auth, "cma__get_api_v1_agents", "{}").await;
    assert_eq!(cancelled.stop_reason, Some(program::StopReason::Cancelled));
    assert!(matches!(
        cancelled.disposition,
        program::Disposition::NotSent
    ));
    assert!(fx.server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn program_wait_is_the_same_durable_decision_as_chat() {
    use crate::services::{
        assistant_settings_service as settings, service_tool_outcome::PendingDecision,
    };
    let fx = setup_cma_fixture("program_card", false).await;
    connect_generic_proxy(&fx.f.state, &fx.f.owner, "generic", &fx.server.uri()).await;
    settings::update(
        &fx.f.state.db,
        &fx.f.owner,
        settings::Update {
            access_mode: Some(crate::models::assistant_settings::AccessMode::AskEveryTime),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let auth = chat_auth(&fx.f).await;
    let name = "generic__request";
    let args = json!({"method":"POST","path":"/items"});
    let result = program_call(&fx.f, &auth, name, &args.to_string()).await;
    assert!(result.program_answer().is_none());
    let program::Disposition::Waiting(wait) = result.disposition else {
        panic!("{result:?}")
    };
    assert_eq!(wait.reason, "acknowledgement_required");
    assert!(result.message.is_none());
    assert!(!format!("{wait:?}").contains(&wait.id));
    assert_eq!(
        wait.owner,
        crate::services::service_tool_outcome::ContinuationOwner::Caller
    );
    let PendingDecision { id, expires_at, .. } = wait;
    for reply in [
        invoke_mcp(&fx.f, &auth, name, args.clone()).await,
        invoke_via_call_tool(&fx.f, &auth, name, args).await,
    ] {
        let card: Value =
            serde_json::from_str(reply.1["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(card["acknowledgement_id"], id);
        assert_eq!(card["expires_at"], json!(expires_at));
    }
    assert!(fx.server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn program_keeps_unparsed_provider_text_for_the_coordinator() {
    let fx = setup_cma_fixture("program_raw", false).await;
    let auth = chat_auth(&fx.f).await;
    let text = " \r\n{\"z\":true,\"a\":1e999,\"z\":42}  \r\n";
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(text, "application/json"))
        .expect(1)
        .mount(&fx.server)
        .await;
    let reply = program_call(&fx.f, &auth, "cma__get_api_v1_agents", "{}").await;
    assert_eq!(reply.content, vec![json!({"type":"text","text":text})]);
    assert!(!format!("{reply:?}").contains("1e999"));
}

#[tokio::test]
async fn request_fields_cannot_select_the_program_origin_and_chat_still_pages() {
    let fx = setup_cma_fixture("program_origin", false).await;
    let key = crate::services::assistant_agent_credential_service::load_for_conversation(
        &fx.f.state.db,
        &fx.f.state.encryption_keys,
        &fx.f.owner,
        &fx.f.row.id,
    )
    .await
    .unwrap()
    .unwrap();
    let text = "🦀".repeat(5000);
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(text.clone()))
        .expect(3)
        .mount(&fx.server)
        .await;
    let name = "cma__get_api_v1_agents";
    let auth = chat_auth(&fx.f).await;
    let result = program_call(&fx.f, &auth, name, "{}").await;
    assert_eq!(result.program_answer(), Some((20000, Ok(json!(text)))));
    let retained =
        fx.f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_tool_result::COLLECTION_NAME);
    assert_eq!(retained.count_documents(doc! {}).await.unwrap(), 0);
    let markers = json!({
        "origin":"program","program":true,"program_origin":"program","programOrigin":"program",
        "program-origin":"program","_program":true,"_origin":"program","internal":true,
        "programs":true,"programsEnabled":true,"programOriginEnabled":true,"_meta":{"origin":"program"}
    });
    let mut wrapped = markers.clone();
    wrapped["tool_name"] = json!(name);
    wrapped["arguments_json"] = json!("{}");
    for (target, args) in [
        (name, markers.clone()),
        (name, json!({})),
        ("nyx__call_tool", wrapped),
    ] {
        let mut envelope = markers.clone();
        envelope["jsonrpc"] = json!("2.0");
        envelope["id"] = json!(1);
        envelope["method"] = json!("tools/call");
        let mut params = markers.clone();
        params["name"] = json!(target);
        let unexpected = args == markers;
        params["arguments"] = args;
        envelope["params"] = params;
        let request = Request::post("/mcp")
            .header("content-type", "application/json")
            .header("x-api-key", key.raw_key.as_str())
            .header("x-nyxid-program-origin", "program")
            .header("x-nyxid-mcp-origin", "program")
            .header("x-nyxid-programs", "true")
            .header("x-program-origin", "true")
            .body(Body::from(envelope.to_string()))
            .unwrap();
        let response = Box::pin(mcp_post(
            State(fx.f.state.clone()),
            Extension(
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Mcp,
                ),
            ),
            request,
        ))
        .await;
        let bytes = to_bytes(response.into_body(), 30000).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        if unexpected {
            assert_eq!(body["result"]["isError"], true);
            assert_eq!(
                body["result"]["structuredContent"]["nyxid_service_outcome"]["error_code"],
                "invalid_tool_arguments"
            );
            assert_eq!(fx.server.received_requests().await.unwrap().len(), 1);
            continue;
        }
        assert_eq!(body["result"]["isError"], false, "{body}");
        let page: Value =
            serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(page["total_bytes"], 20000);
        let mut assembled = page["content"].as_str().unwrap().to_owned();
        for part in 1..page["parts"].as_u64().unwrap() {
            let (_, reply) = invoke_mcp(
                &fx.f,
                &auth,
                crate::services::assistant_tool_result_service::TOOL_NAME,
                json!({"ref":page["ref"],"part":part}),
            )
            .await;
            let next: Value =
                serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            assembled.push_str(next["content"].as_str().unwrap());
        }
        assert_eq!(assembled, text);
    }
    assert_eq!(retained.count_documents(doc! {}).await.unwrap(), 2);
}

#[tokio::test]
async fn program_async_approval_keeps_original_deadline_and_distinct_invocations() {
    use crate::models::{
        approval_request,
        service_approval_config::{self, ApprovalMode, ServiceApprovalConfig},
    };
    let f = Box::pin(orchestrator_fixture("program_async_approval")).await;
    let db = &f.state.db;
    let server = MockServer::start().await;
    let mut catalog = crate::test_utils::test_auto_connected_catalog_service();
    catalog.slug = "execution-fixture".into();
    catalog.base_url = server.uri();
    db.collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(&catalog)
        .await
        .unwrap();
    let id = connected(db, &f.owner, &catalog.slug, &server.uri()).await;
    db.collection::<bson::Document>(user_service::COLLECTION_NAME)
        .update_one(
            doc! {"_id":id},
            doc! {"$set":{"catalog_service_id":&catalog.id}},
        )
        .await
        .unwrap();
    db.collection(service_endpoint::COLLECTION_NAME)
        .insert_one(crate::test_utils::test_service_endpoint(
            &catalog.id,
            "status",
            "GET",
            "/status",
        ))
        .await
        .unwrap();
    let created = crate::services::key_service::create_api_key(
        db,
        &f.owner,
        "Service test",
        "proxy",
        None,
        None,
        None,
        None,
        Some(true),
        Some(false),
        Some(true),
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let now = chrono::Utc::now();
    db.collection(service_approval_config::COLLECTION_NAME)
        .insert_one(ServiceApprovalConfig {
            disabled: false,
            grant_expiry_days: None,
            approvers: Default::default(),
            id: Uuid::new_v4().to_string(),
            user_id: f.owner.clone(),
            service_id: catalog.id,
            service_name: catalog.name,
            approval_required: true,
            approval_mode: ApprovalMode::PerRequest,
            rules: vec![],
            default_effect: None,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    crate::services::execution_permission_dispatch::phase_b_tests::enroll(db, &f.owner).await;
    let mut headers = HeaderMap::new();
    headers.insert("x-api-key", created.full_key.parse().unwrap());
    headers.insert("x-nyxid-approval-mode", HeaderValue::from_static("async"));
    let mut decisions = Vec::new();
    for _ in 0..2 {
        let auth = Box::pin(authenticate_mcp(&f.state, &headers, false))
            .await
            .unwrap();
        auth.execution_permission
            .as_ref()
            .unwrap()
            .capture_idempotency(&headers);
        let reply = tokio::time::timeout(
            Duration::from_secs(15),
            program_call(&f, &auth, "execution-fixture__status", "{}"),
        )
        .await
        .unwrap();
        let program::Disposition::Waiting(wait) = reply.disposition else {
            panic!("{reply:?}")
        };
        assert_eq!(wait.reason, "approval_required");
        assert_eq!(
            wait.owner,
            crate::services::service_tool_outcome::ContinuationOwner::ExecutionProposal
        );
        let stored = db
            .collection::<approval_request::ApprovalRequest>(approval_request::COLLECTION_NAME)
            .find_one(doc! {"_id":&wait.id,"status":"pending"})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(wait.expires_at, stored.expires_at);
        decisions.push(wait.id);
    }
    assert_ne!(decisions[0], decisions[1]);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn program_preserves_text_attachments_without_retention_handles() {
    let fx = setup_cma_fixture("program_attachment", false).await;
    let auth = chat_auth(&fx.f).await;
    let text = " provider attachment_id\r\n ";
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(text, "application/octet-stream")
                .insert_header("content-disposition", "attachment; filename=sample.txt"),
        )
        .expect(2)
        .mount(&fx.server)
        .await;
    let name = "cma__get_api_v1_agents";
    let (_, wire) = invoke_via_call_tool(&fx.f, &auth, name, json!({})).await;
    let note = wire["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        note.starts_with(text) && note.contains("nyx__attachment_read"),
        "{note}"
    );
    let result = program_call(&fx.f, &auth, name, "{}").await;
    assert_eq!(result.program_answer(), Some((text.len(), Ok(json!(text)))));
}

pub(crate) mod programs_tests {
    use super::*;
    use crate::services::{feature_flag_service as flags, security_readiness_service as readiness};

    pub(crate) async fn enable(f: &Fixture) {
        crate::services::mcp_programs::ensure_indexes(&f.state.db)
            .await
            .unwrap();
        readiness::ready_test_replica(&f.state.db).await;
        flags::set_platform_override(
            &f.state.db,
            flags::MCP_PROGRAMS_FLAG_KEY,
            &flags::FlagTarget::User(f.owner.clone()),
            true,
            &f.owner,
        )
        .await
        .unwrap();
    }

    pub(crate) async fn chat_key(f: &Fixture) -> String {
        crate::services::assistant_agent_credential_service::load_for_conversation(
            &f.state.db,
            &f.state.encryption_keys,
            &f.owner,
            &f.row.id,
        )
        .await
        .unwrap()
        .unwrap()
        .raw_key
        .to_string()
    }

    async fn post(f: &Fixture, key: &str, method: &str, params: Value) -> Value {
        let request = Request::post("/mcp")
            .header("content-type", "application/json")
            .header("x-api-key", key)
            .header("user-agent", "programs-test")
            .body(Body::from(
                json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string(),
            ))
            .unwrap();
        let response = Box::pin(mcp_post(
            State(f.state.clone()),
            Extension(
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Mcp,
                ),
            ),
            request,
        ))
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let raw = to_bytes(response.into_body(), 2_000_000).await.unwrap();
        let envelope: Value = serde_json::from_slice(&raw).unwrap();
        assert!(envelope.get("error").is_none(), "{envelope}");
        envelope["result"].clone()
    }

    pub(crate) async fn run(f: &Fixture, key: &str, args: Value, wrapped: bool) -> Value {
        let params = if wrapped {
            json!({"name":"nyx__call_tool","arguments":{"tool_name":programs::NAME,"arguments_json":args.to_string()}})
        } else {
            json!({"name":programs::NAME,"arguments":args})
        };
        let result = post(f, key, "tools/call", params).await;
        let body =
            program_engine::Data::parse(result["content"][0]["text"].as_str().unwrap().as_bytes())
                .unwrap()
                .to_json();
        assert_eq!(result["isError"], body["status"] == "error");
        body
    }

    #[tokio::test]
    async fn failed_reply_program_uses_changes_on_error() {
        let fx = setup_cma_fixture("program_effect", false).await;
        let f = &fx.f;
        connect_generic_proxy(&f.state, &f.owner, "orders", &fx.server.uri()).await;
        let key = autopilot(f).await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
            .mount(&fx.server)
            .await;
        for (code, changes) in [
            ("throw new Error('failed')", 0),
            (
                "await nyx.orders.request({method:'POST',path:'/orders'}); throw new Error('failed')",
                1,
            ),
        ] {
            let out = run(f, &key, json!({"code":code}), changes == 1).await;
            assert_eq!(out["status"], "error", "{out}");
            assert_eq!(out["changes"], changes, "{out}");
            let turn = engine::get(&f.state.db, &f.owner, &f.row.id)
                .await
                .unwrap()
                .active_turn
                .unwrap();
            let program = turn
                .activities
                .iter()
                .rev()
                .find(|a| a.label == "nyx__run_code")
                .unwrap();
            assert_eq!(
                program.action_class,
                (changes == 0).then_some(ActivityClass::Read)
            );
        }
        let reply = failed_reply(f, "model_silent").await;
        let actions = &reply["action_outcome"]["actions"];
        assert_eq!(actions[0]["summary"], "Failed: nyx__run_code");
        assert_eq!(actions[0]["status"], "failed");
        assert_eq!(actions[1]["summary"], "Outcome uncertain: nyx__run_code");
        assert_eq!(actions[1]["status"], "uncertain");
        assert_eq!(actions[2]["status"], "completed");
    }

    #[tokio::test]
    async fn program_omits_undefined_fields_in_requests_results_and_logs() {
        let fx = setup_cma_fixture("programs_undefined", false).await;
        let f = &fx.f;
        connect_generic_proxy(&f.state, &f.owner, "orders", &fx.server.uri()).await;
        let key = autopilot(f).await;
        Mock::given(method("POST"))
            .and(path("/orders"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ids":[12,19]})))
            .expect(1)
            .mount(&fx.server)
            .await;
        let args = json!({"code":r#"
            const body = {id:"B08", after:undefined, values:[undefined,2]};
            console.log(body);
            const {ids} = await nyx.orders.request({method:"POST", path:"/orders", body, query:undefined});
            return {ids, count:ids.length, structure:ids.length ? undefined : "empty", values:body.values};
        "#});
        let out = run(f, &key, args, true).await;
        assert_eq!(
            out["value"],
            json!({"ids":[12,19],"count":2,"values":[null,2]}),
            "{out}"
        );
        assert_eq!(out["log"], json!([r#"{"id":"B08","values":[null,2]}"#]));
        let requests = fx.server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            serde_json::from_slice::<Value>(&requests[0].body).unwrap(),
            json!({"id":"B08","values":[null,2]})
        );
        let conversation = f
            .state
            .db
            .collection::<bson::Document>(CONVERSATIONS)
            .find_one(doc! {"_id":&f.row.id})
            .await
            .unwrap()
            .unwrap();
        let activities = conversation
            .get_document("active_turn")
            .unwrap()
            .get_array("activities")
            .unwrap();
        assert_eq!(activities.len(), 2);
        assert_eq!(
            activities[0].as_document().unwrap().get_str("label"),
            Ok(programs::NAME)
        );
        assert_ne!(
            activities[1]
                .as_document()
                .unwrap()
                .get_str("label")
                .unwrap(),
            programs::NAME
        );
    }

    #[tokio::test]
    async fn invalid_program_values_have_fixed_public_messages() {
        let fx = setup_cma_fixture("programs_json_errors", false).await;
        let f = &fx.f;
        enable(f).await;
        let key = chat_key(f).await;
        let arguments_message = "Pass one JSON object matching the tool's arguments. Use strings, finite numbers, booleans, null, arrays and plain objects. Remove NaN, Infinity, functions, symbols, big integers, getters and cycles.";
        for (code, error, message, call) in [
            (
                "return {private_field:NaN}",
                "invalid_result",
                "Return only JSON values. Use strings, finite numbers, booleans, null, arrays and plain objects. Remove NaN, Infinity, functions, symbols, big integers, getters and cycles.",
                None,
            ),
            (
                "return await nyx.cma.get_api_v1_agents({private_field:()=>1})",
                "invalid_arguments",
                arguments_message,
                None,
            ),
            (
                "return await nyx.cma.get_api_v1_agents({acknowledgement_id:'private_field'})",
                "invalid_arguments",
                arguments_message,
                Some(1),
            ),
        ] {
            let out = run(f, &key, json!({"code":code}), false).await;
            assert_eq!(out["error"], error, "{out}");
            assert_eq!(out["message"], message);
            assert_eq!(out.get("call").cloned(), call.map(Value::from));
            assert!(out.get("line").is_none() && out.get("column").is_none());
            assert!(!out.to_string().contains("private_field"));
            assert_eq!(last_active_activity_json(f).await["label"], programs::NAME);
        }
        assert!(fx.server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn reads_through_authenticated_mcp_and_obeys_the_switch() {
        let fx = setup_cma_fixture("programs_reads", false).await;
        let f = &fx.f;
        let key = chat_key(f).await;
        let args = json!({"code":"const x: number[] = await Promise.all([nyx.cma.get_api_v1_agents({}), nyx.call('cma__get_api_v1_agents', {})]); return x;"});
        assert_eq!(
            run(f, &key, args.clone(), false).await["error"],
            "programs_unavailable"
        );
        enable(f).await;
        Mock::given(method("GET"))
            .and(path("/api/v1/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!(7)))
            .expect(2)
            .mount(&fx.server)
            .await;
        let body = run(f, &key, args.clone(), true).await;
        assert_eq!(body["status"], "done", "{body}");
        assert_eq!(body["value"], json!([7, 7]));
        assert_eq!(body["calls"], 2);
        assert_eq!(body["changes"], 0);
        assert!(body["fuel"].as_u64().unwrap() > 0);
        assert_eq!(fx.server.received_requests().await.unwrap().len(), 2);
        let row = f
            .state
            .db
            .collection::<bson::Document>(crate::models::mcp_program_run::RUNS)
            .find_one(doc! {"_id":body["run"].as_str().unwrap()})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.get_str("state"), Ok("done"));
        assert!(matches!(
            row.get("final_answer"),
            None | Some(bson::Bson::Null)
        ));
        let audit = f
            .state
            .db
            .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
            .find_one(doc! {"event_type":"mcp_program_finished","user_id":&f.owner})
            .await
            .unwrap()
            .unwrap();
        assert!(!audit.to_string().contains("get_api_v1_agents"));
        use sha2::{Digest, Sha256};
        let hash = hex::encode(Sha256::digest(args["code"].as_str().unwrap().as_bytes()));
        assert_eq!(
            audit
                .get_document("event_data")
                .unwrap()
                .get_str("source_sha256")
                .unwrap(),
            hash
        );
    }

    #[tokio::test]
    async fn program_read_cost_and_fresh_agent_limits() {
        use mongodb::event::{EventHandler, command::CommandEvent};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let mut fx = setup_cma_fixture("program_reads_meter", false).await;
        let f = &mut fx.f;
        let key = chat_key(f).await;
        enable(f).await;
        let count = Arc::new(AtomicUsize::new(0));
        let recorded = count.clone();
        let mut options =
            mongodb::options::ClientOptions::parse(crate::test_utils::selected_test_database_uri())
                .await
                .unwrap();
        options.command_event_handler = Some(EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event
                && matches!(
                    event.command_name.as_str(),
                    "find" | "aggregate" | "count" | "distinct" | "getMore"
                )
            {
                recorded.fetch_add(1, Ordering::Relaxed);
            }
        }));
        f.state.db = mongodb::Client::with_options(options)
            .unwrap()
            .database(f.state.db.name());
        Mock::given(method("GET"))
            .and(path("/api/v1/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!(7)))
            .expect(4)
            .mount(&fx.server)
            .await;
        let direct = json!({"name":"nyx__call_tool","arguments":{"tool_name":"cma__get_api_v1_agents","arguments_json":"{}"}});
        let response = post(f, &key, "tools/call", direct).await;
        assert_eq!(response["isError"], false);
        let single = count.swap(0, Ordering::Relaxed);
        let one = run(
            f,
            &key,
            json!({"code":"return await nyx.cma.get_api_v1_agents({})"}),
            false,
        )
        .await;
        assert_eq!(one["value"], 7, "{one}");
        let first = count.swap(0, Ordering::Relaxed);
        let two = run(f,&key,json!({"code":"await nyx.cma.get_api_v1_agents({}); return await nyx.cma.get_api_v1_agents({})"}),false).await;
        assert_eq!(two["value"], 7, "{two}");
        let both = count.swap(0, Ordering::Relaxed);
        eprintln!(
            "program read commands direct={single} one={first} two={both} incremental={}",
            both.saturating_sub(first)
        );
        assert!(single > 0 && both > first);
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", key.parse().unwrap());
        let auth = authenticate_mcp(&f.state, &headers, false).await.unwrap();
        assert!(!format!("{:?}", auth.program_credentials).contains(&key));
        f.state
            .db
            .collection::<bson::Document>("api_keys")
            .update_one(
                doc! {"_id":&f.row.credential_api_key_id},
                doc! {"$set":{"rate_limit_per_second":1,"rate_limit_burst":2}},
            )
            .await
            .unwrap();
        programs::check_refresh_for_test(&f.state, &auth).await;
    }

    #[tokio::test]
    async fn five_inner_calls_observe_the_one_per_second_key_before_preparation() {
        let fx = setup_cma_fixture("program_key_rate", false).await;
        let f = &fx.f;
        let key = chat_key(f).await;
        enable(f).await;
        f.state
            .db
            .collection::<bson::Document>("api_keys")
            .update_one(
                doc! {"_id":&f.row.credential_api_key_id},
                doc! {"$set":{"rate_limit_per_second":1,"rate_limit_burst":1}},
            )
            .await
            .unwrap();
        Mock::given(method("GET"))
            .and(path("/api/v1/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!(7)))
            .expect(5)
            .mount(&fx.server)
            .await;
        let start = tokio::time::Instant::now();
        let out = tokio::time::timeout(std::time::Duration::from_secs(40),
            run(f,&key,json!({"code":"return await Promise.all(Array.from({length:5}, () => nyx.cma.get_api_v1_agents({})))"}),false))
            .await.expect("five reads must progress even with the four-connection test pool");
        assert_eq!(out["value"], json!([7, 7, 7, 7, 7]), "{out}");
        assert!(start.elapsed() >= std::time::Duration::from_secs(4));
        assert_eq!(fx.server.received_requests().await.unwrap().len(), 5);
    }

    #[tokio::test]
    async fn mixed_fleet_suppresses_discovery_and_entry() {
        let fx = setup_cma_fixture("programs_mix", false).await;
        let f = &fx.f;
        let key = chat_key(f).await;
        enable(f).await;
        let legacy = readiness::overlapping_test_replica(&f.state.db).await;
        readiness::remove_test_replica_capability(&f.state.db, &legacy, readiness::MCP_PROGRAMS)
            .await;
        assert!(
            readiness::require_flag_enable(&f.state.db, flags::MCP_PROGRAMS_FLAG_KEY)
                .await
                .is_err()
        );
        let list = post(f, &key, "tools/list", json!({})).await;
        assert!(!list.to_string().contains(programs::NAME));
        for wrapped in [false, true] {
            let out = run(f, &key, json!({"code":"return 1"}), wrapped).await;
            assert_eq!(out["error"], "programs_unavailable");
        }
        assert_eq!(
            f.state
                .db
                .collection::<bson::Document>(crate::models::mcp_program_run::RUNS)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn complete_text_and_public_failure_reach_javascript() {
        let fx = setup_cma_fixture("programs_text", false).await;
        let f = &fx.f;
        enable(f).await;
        let key = chat_key(f).await;
        let raw = " \r\n{\"id\":9007199254740992,\"id\":3}\r\n";
        Mock::given(method("GET"))
            .and(path("/api/v1/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(raw, "application/json"))
            .expect(1)
            .mount(&fx.server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/sandboxes"))
            .respond_with(ResponseTemplate::new(409).set_body_raw("public conflict", "text/plain"))
            .expect(1)
            .mount(&fx.server)
            .await;
        let out = run(f, &key, json!({"code": "const a = await nyx.cma.get_api_v1_agents({}); try { await nyx.cma.get_api_v1_sandboxes({}) } catch(e) { return [a,e.code,e.message,e.value] }"}), false).await;
        let public = "Error (409): public conflict";
        assert_eq!(
            out["value"],
            json!([raw, "tool_error", public, public]),
            "{out}"
        );
        let conversation = f
            .state
            .db
            .collection::<bson::Document>(CONVERSATIONS)
            .find_one(doc! {"_id": &f.row.id})
            .await
            .unwrap()
            .unwrap();
        let activities = conversation
            .get_document("active_turn")
            .unwrap()
            .get_array("activities")
            .unwrap();
        assert_eq!(activities.len(), 3);
        let recorded = serde_json::to_string(activities).unwrap();
        assert!(!recorded.contains("public conflict"));
        assert!(!recorded.contains("9007199254740992"));
        assert!(!recorded.contains("const a ="));
    }

    #[tokio::test]
    async fn direct_and_wrapped_reject_invalid_input_before_admission() {
        let fx = setup_cma_fixture("programs_invalid", false).await;
        let key = chat_key(&fx.f).await;
        enable(&fx.f).await;
        for wrapped in [false, true] {
            let error = run(&fx.f, &key, json!({"code":"return 1","run":null}), wrapped).await;
            assert_eq!(error["error"], "invalid_input");
        }
        assert_eq!(
            fx.f.state
                .db
                .collection::<bson::Document>(crate::models::mcp_program_run::RUNS)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        assert!(fx.server.received_requests().await.unwrap().is_empty());
    }

    pub(super) async fn autopilot(f: &Fixture) -> String {
        use crate::services::assistant_settings_service as settings;
        enable(f).await;
        settings::update(
            &f.state.db,
            &f.owner,
            settings::Update {
                access_mode: Some(crate::models::assistant_settings::AccessMode::Autopilot),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        chat_key(f).await
    }

    pub(crate) async fn caught_refusal(f: &Fixture, key: &str, name: &str, input: Value) -> Value {
        check_refusal(f, key, name, input, None).await
    }

    pub(crate) async fn check_refusal(
        f: &Fixture,
        key: &str,
        name: &str,
        input: Value,
        unsent: Option<(&str, &str)>,
    ) -> Value {
        let (_, single) = Box::pin(invoke_via_call_tool(
            f,
            &chat_auth(f).await,
            name,
            input.clone(),
        ))
        .await;
        let single = &single["result"];
        assert_eq!(single["isError"], true, "{single}");
        let reason = single["content"][0]["text"].as_str().unwrap();
        assert!(!reason.is_empty());
        let ordinary = last_active_activity_json(f).await;
        assert!(ordinary["service_outcome"]["stage"].is_string());
        let args = json!({"code":format!(
            "try {{ return await nyx.call('{name}',{input}) }} catch(e) {{ return [e.code,e.message] }}"
        )});
        let refused = Box::pin(run(f, key, args.clone(), false)).await;
        assert_eq!(
            refused["value"],
            json!(["call_failed", reason]),
            "{refused}"
        );
        assert_eq!(refused["changes"], 0);
        let inner = last_active_activity_json(f).await;
        assert_ne!(inner["id"], ordinary["id"]);
        let mut expected = ordinary["service_outcome"].clone();
        if let Some((stage, code)) = unsent {
            assert_eq!(expected["stage"], "transport_unknown");
            assert_eq!(expected["error_code"], "execution_failed");
            expected["stage"] = json!(stage);
            expected["error_code"] = json!(code);
        }
        assert_eq!(inner["service_outcome"], expected);
        args
    }

    pub(super) async fn repaired(f: &Fixture, key: &str, mut args: Value) {
        args["run"] = json!("new");
        let result = Box::pin(run(f, key, args, false)).await;
        assert_eq!(result["value"], json!({"ok":true}), "{result}");
        assert_eq!(result["changes"], 1);
    }

    #[tokio::test]
    async fn program_removed_operation_stops_before_dispatch() {
        let fx = setup_cma_fixture("program_removed", false).await;
        let f = &fx.f;
        enable(f).await;
        let auth = chat_auth(f).await;
        let name = "cma__get_api_v1_agents";
        f.state
            .db
            .collection::<ServiceEndpoint>(service_endpoint::COLLECTION_NAME)
            .delete_one(doc! {"service_id":&fx.catalog_id,"name":"get_api_v1_agents"})
            .await
            .unwrap();
        let result = program::call(
            &f.state,
            &auth,
            None,
            crate::services::billing::route_inventory::internal_node_dispatch_permit(),
            name,
            "{}",
        )
        .await;
        assert!(matches!(result.disposition, program::Disposition::NotSent));
        assert_eq!(result.stop_reason, Some(program::StopReason::Revoked));
        assert!(fx.server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn program_node_destination_refusal_releases_change() {
        use crate::services::{
            node_service,
            node_ws_manager::{NodeOutboundMessage, NodeProxyResponse, NodeWsManager},
        };
        let mut f = Box::pin(orchestrator_fixture("program_node_refusal")).await;
        let key = autopilot(&f).await;
        f.state.node_ws_manager = std::sync::Arc::new(NodeWsManager::new(10, 100));
        let (_, token, _) =
            node_service::create_registration_token(&f.state.db, &f.owner, "orders-node", 10, 3600)
                .await
                .unwrap();
        let (node, _, _) =
            node_service::register_node(&f.state.db, &f.state.encryption_keys, &token, None)
                .await
                .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let manager = f.state.node_ws_manager.clone();
        manager.register_connection(&node.id, tx);
        let id = connected(&f.state.db, &f.owner, "orders", "https://node.example.com").await;
        f.state
            .db
            .collection::<bson::Document>(user_service::COLLECTION_NAME)
            .update_one(doc! {"_id":id}, doc! {"$set":{"node_id":&node.id}})
            .await
            .unwrap();
        let responder = tokio::spawn(async move {
            for attempt in 0..3 {
                let Some(NodeOutboundMessage::Text(text)) = rx.recv().await else {
                    panic!("missing request")
                };
                let frame: Value = serde_json::from_str(&text).unwrap();
                let id = frame["request_id"].as_str().unwrap();
                if attempt < 2 {
                    manager.deliver_proxy_error(
                        &node.id,
                        id,
                        "refused",
                        403,
                        false,
                        Some("node_credential_destination_mismatch"),
                    );
                } else {
                    manager.deliver_proxy_response(
                        &node.id,
                        NodeProxyResponse {
                            request_id: id.into(),
                            status: 200,
                            headers: vec![],
                            body: br#"{"ok":true}"#.to_vec(),
                        },
                    );
                }
            }
        });
        let args = caught_refusal(
            &f,
            &key,
            "orders__request",
            json!({"method":"POST","path":"/orders"}),
        )
        .await;
        repaired(&f, &key, args).await;
        responder.await.unwrap();
    }

    pub(crate) async fn scoped_delegation(
        f: &Fixture,
        connection: &str,
        endpoint: &ServiceEndpoint,
    ) {
        let scope: crate::models::agent_operation_scope::AgentOperationScope = serde_json::from_value(json!({
            "revision":1,"catalog_service_id":endpoint.service_id,
            "operations":[{"endpoint_id":endpoint.id,"rule":{"method":"POST","path_template":endpoint.path}}]
        })).unwrap();
        let scopes = crate::models::agent_operation_scope::OperationScopes::from([(
            connection.to_owned(),
            scope,
        )]);
        f.state
            .db
            .collection::<bson::Document>("api_keys")
            .update_one(
                doc! {"_id":&f.chat.api_key_id},
                doc! {"$set":{"assistant_operation_scopes":bson::to_bson(&scopes).unwrap()}},
            )
            .await
            .unwrap();
        let services = f
            .state
            .db
            .collection::<bson::Document>(user_service::COLLECTION_NAME);
        let filter = doc! {"_id":connection};
        services
            .update_one(filter, doc! {"$set":{"inject_delegation_token":true}})
            .await
            .unwrap();
    }

    pub(crate) async fn stop_delegation(f: &Fixture, connection: &str) {
        f.state
            .db
            .collection::<bson::Document>(user_service::COLLECTION_NAME)
            .update_one(
                doc! {"_id":connection},
                doc! {"$set":{"inject_delegation_token":false}},
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn program_scoped_delegation_refusal_releases_change() {
        let fx = setup_cma_fixture("program_delegation", false).await;
        let f = &fx.f;
        let key = autopilot(f).await;
        let endpoint =
            crate::test_utils::test_service_endpoint(&fx.catalog_id, "update", "POST", "/update");
        f.state
            .db
            .collection::<ServiceEndpoint>(service_endpoint::COLLECTION_NAME)
            .insert_one(&endpoint)
            .await
            .unwrap();
        scoped_delegation(f, &fx.connection_id, &endpoint).await;
        let args = caught_refusal(f, &key, "cma__update", json!({})).await;
        assert!(fx.server.received_requests().await.unwrap().is_empty());
        stop_delegation(f, &fx.connection_id).await;
        Mock::given(path("/update"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
            .expect(1)
            .mount(&fx.server)
            .await;
        repaired(f, &key, args).await;
    }

    #[tokio::test]
    async fn program_token_exchange_refusal_releases_change() {
        use crate::handlers::credential_record_fixtures::KeySecret;
        let fx = setup_cma_fixture("program_exchange", false).await;
        let f = &fx.f;
        let key = autopilot(f).await;
        let credential = Uuid::new_v4().to_string();
        KeySecret::Credential.insert(&f.state.db, &f.state.encryption_keys,doc! {
            "_id":&credential,"user_id":&f.owner,"label":"exchange","credential_type":"api_key",
            "status":"active","created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()
        },b"{}").await;
        f.state
            .db
            .collection::<bson::Document>(user_service::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&fx.connection_id},
                doc! {"$set":{"auth_method":"token_exchange","api_key_id":credential}},
            )
            .await
            .unwrap();
        let config = downstream_service::TokenExchangeConfig {
            endpoint: format!("{}/token", fx.server.uri()),
            request_encoding: "json".into(),
            request_template: json!({}),
            token_response_path: "token".into(),
            ttl_response_path: None,
            default_ttl_secs: 60,
            injection: "bearer".into(),
            error_code_path: None,
            error_message_path: None,
            credential_fields: vec![],
        };
        f.state
            .db
            .collection::<bson::Document>(downstream_service::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&fx.catalog_id},
                doc! {"$set":{"token_exchange_config":bson::to_bson(&config).unwrap()}},
            )
            .await
            .unwrap();
        f.state
            .db
            .collection(service_endpoint::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_service_endpoint(
                &fx.catalog_id,
                "update",
                "POST",
                "/update",
            ))
            .await
            .unwrap();
        Mock::given(path("/token"))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({"error":"refused"})))
            .expect(2)
            .mount(&fx.server)
            .await;
        let args = check_refusal(
            f,
            &key,
            "cma__update",
            json!({}),
            Some(("connection_unavailable", "channel_platform_error")),
        )
        .await;
        assert_eq!(fx.server.received_requests().await.unwrap().len(), 2);
        fx.server.verify().await;
        fx.server.reset().await;
        Mock::given(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"token":"test"})))
            .expect(1)
            .mount(&fx.server)
            .await;
        Mock::given(path("/update"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
            .expect(1)
            .mount(&fx.server)
            .await;
        repaired(f, &key, args).await;
    }

    #[tokio::test]
    async fn changed_answer_repeats_and_lost_change_stays_blocked() {
        for status in [200, 202, 408, 503, 504] {
            let fx = setup_cma_fixture("programs_change", false).await;
            let f = &fx.f;
            connect_generic_proxy(&f.state, &f.owner, "orders", &fx.server.uri()).await;
            let key = chat_key(f).await;
            enable(f).await;
            Mock::given(method("POST"))
                .and(path("/orders"))
                .respond_with(ResponseTemplate::new(status).set_body_json(json!({"id":7})))
                .expect(1)
                .mount(&fx.server)
                .await;
            use crate::services::assistant_settings_service as settings;
            settings::update(
                &f.state.db,
                &f.owner,
                settings::Update {
                    access_mode: Some(crate::models::assistant_settings::AccessMode::Autopilot),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let mut args = json!({"code":r#"
                const body = {"$serde_json::private::RawValue":"ordinary text"};
                const answer = await nyx.orders.request({method:"POST", path:"/orders", body});
                return {id:answer.id, body};
            "#});
            let first = run(f, &key, args.clone(), false).await;
            assert_eq!(first["changes"], 1, "{first}");
            let second = run(f, &key, args.clone(), true).await;
            assert_eq!(second["run"], first["run"]);
            assert_eq!(second["repeated"], true, "{second}");
            if matches!(status, 200 | 202) {
                assert_eq!(first["value"]["id"], 7);
                assert_eq!(
                    first["value"]["body"]["$serde_json::private::RawValue"],
                    "ordinary text"
                );
                assert_eq!(second["value"], first["value"]);
                let requests = fx.server.received_requests().await.unwrap();
                assert_eq!(
                    program_engine::Data::parse(&requests[0].body)
                        .unwrap()
                        .to_json(),
                    first["value"]["body"]
                );
            } else {
                assert_eq!(first["error"], "outcome_unknown");
                args["run"] = json!("new");
                let blocked = run(f, &key, args, false).await;
                assert_eq!(blocked["error"], "outcome_unknown");
                assert_eq!(blocked["changes"], 0);
            }
            assert_eq!(fx.server.received_requests().await.unwrap().len(), 1);
        }
    }
    #[tokio::test]
    async fn approval_is_parked_with_the_card_and_reused_on_another_connection() {
        use crate::models::assistant_acknowledgement::COLLECTION_NAME;
        use crate::services::{
            assistant_acknowledgement_service as cards, assistant_settings_service as settings,
        };
        for allowed in [true, false] {
            let mut fx = setup_cma_fixture("programs_decide", false).await;
            let f = &mut fx.f;
            enable(f).await;
            connect_generic_proxy(&f.state, &f.owner, "orders", &fx.server.uri()).await;
            settings::update(
                &f.state.db,
                &f.owner,
                settings::Update {
                    access_mode: Some(crate::models::assistant_settings::AccessMode::AskEveryTime),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            Mock::given(method("POST"))
                .and(path("/orders"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1})))
                .expect(u64::from(allowed))
                .mount(&fx.server)
                .await;
            let key = chat_key(f).await;
            let mut args =
                json!({"code":"return await nyx.orders.request({method:'POST',path:'/orders'})"});
            let wait = run(f, &key, args.clone(), false).await;
            assert_eq!(wait["status"], "waiting", "{wait}");
            assert_eq!(wait["changes"], 0);
            let turn = engine::get(&f.state.db, &f.owner, &f.row.id)
                .await
                .unwrap()
                .active_turn
                .unwrap();
            let program = turn
                .activities
                .iter()
                .find(|a| a.label == "nyx__run_code")
                .unwrap();
            assert_eq!(program.action_class, None);
            args["run"] = wait["run"].clone();
            assert_eq!(run(f, &key, args.clone(), true).await, wait);
            let rows = f.state.db.collection::<bson::Document>(COLLECTION_NAME);
            let filter = doc! {"conversation_id":&f.row.id,"status":"pending"};
            assert_eq!(rows.count_documents(filter.clone()).await.unwrap(), 1);
            let card = rows.find_one(filter).await.unwrap().unwrap();
            let id = card.get_str("_id").unwrap();
            assert!(!wait.to_string().contains(id));
            assert!(fx.server.received_requests().await.unwrap().is_empty());
            Box::pin(cards::decide(&f.state.db, &f.owner, &f.row.id, id, allowed))
                .await
                .unwrap();
            if allowed {
                f.finish_turn(&f.row).await;
                let request = engine::TurnRequest {
                    acknowledgement_id: Some(id.into()),
                    retry_of: None,
                    attachment_ids: vec![],
                    agent_id: None,
                    conversation_id: Some(f.row.id.clone()),
                    text: "Continue".into(),
                    model: None,
                    access_mode: None,
                };
                let next = Box::pin(engine::begin_turn(
                    &f.state.db,
                    &f.owner,
                    engine::TurnStart::from(&request),
                    &f.state.encryption_keys,
                ))
                .await
                .unwrap();
                assert_ne!(
                    next.active_turn.as_ref().unwrap().turn_id,
                    f.row.active_turn.as_ref().unwrap().turn_id
                );
                f.row = next;
            }
            // The continuation has no in-process state from the first server.
            let uri = crate::test_utils::selected_test_database_uri();
            let client = mongodb::Client::with_uri_str(uri).await.unwrap();
            let db = client.database(f.state.db.name());
            f.state = crate::test_utils::test_app_state(db);
            let out = run(f, &key, args.clone(), false).await;
            if allowed {
                assert_eq!(out["value"]["id"], 1, "{out}");
                assert_eq!(out["changes"], 1);
                assert_eq!(run(f, &key, args.clone(), true).await["repeated"], true);
                f.finish_turn(&f.row).await;
                f.begin_turn(
                    crate::models::assistant_conversation::TurnOrigin::User,
                    "New question",
                )
                .await;
                assert_eq!(run(f, &key, args, false).await["error"], "run_not_found");
            } else {
                assert_eq!(out["error"], "denied", "{out}");
            }
            assert_eq!(
                fx.server.received_requests().await.unwrap().len(),
                usize::from(allowed)
            );
            let events = f
                .state
                .db
                .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME);
            for event in ["mcp_program_waiting", "mcp_program_finished"] {
                assert_eq!(
                    events
                        .count_documents(doc! {"user_id":&f.owner,"event_type":event,"user_agent":"programs-test","api_key_name":{"$type":"string"}})
                        .await
                        .unwrap(),
                    1
                );
            }
        }
    }

    #[tokio::test]
    async fn discovery_is_conditional_and_preserves_ordinary_wire_results() {
        let fx = setup_cma_fixture("programs_list", false).await;
        let f = &fx.f;
        let key = chat_key(f).await;
        Mock::given(method("GET"))
            .and(path("/api/v1/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[]})))
            .expect(2)
            .mount(&fx.server)
            .await;
        let ordinary = json!({"name":"nyx__call_tool","arguments":{"tool_name":"cma__get_api_v1_agents","arguments_json":"{}"}});
        let before = post(f, &key, "tools/list", json!({})).await;
        let call = post(f, &key, "tools/call", ordinary.clone()).await;
        let search =
            json!({"name":"nyx__search_tools","arguments":{"query":"cma__get_api_v1_agents"}});
        let off = post(f, &key, "tools/call", search.clone()).await;
        assert!(!before.to_string().contains(programs::NAME));
        assert!(!off.to_string().contains("nyx.cma."));
        enable(f).await;
        let enabled = post(f, &key, "tools/list", json!({})).await;
        for name in [programs::NAME, "nyx__search_tools"] {
            let row = enabled["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["name"] == name)
                .unwrap();
            assert!(
                row["description"].as_str().unwrap().len() + row["inputSchema"].to_string().len()
                    < 4500
            );
            if name == programs::NAME {
                assert_eq!(row["annotations"]["destructiveHint"], true);
                assert_eq!(row["annotations"]["readOnlyHint"], false);
                assert_eq!(row["inputSchema"]["additionalProperties"], false);
                assert_eq!(
                    row["inputSchema"]["properties"].as_object().unwrap().len(),
                    2
                );
            }
        }
        let full = post(f, &key, "tools/call", search.clone()).await;
        assert_eq!(off, full);
        let mut typed = search.clone();
        typed["arguments"]["detail"] = json!("signatures");
        let on = post(f, &key, "tools/call", typed).await;
        assert!(on.to_string().len() <= 10_000);
        assert!(
            on.to_string().contains("nyx.cma.get_api_v1_agents("),
            "{on}"
        );
        let results = post(
            f,
            &key,
            "tools/call",
            json!({"name":"nyx__search_tools","arguments":{"query":programs::NAME}}),
        )
        .await;
        let body: Value =
            serde_json::from_str(results["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(
            body["matches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["name"] == programs::NAME)
        );
        flags::set_platform_override(
            &f.state.db,
            flags::MCP_PROGRAMS_FLAG_KEY,
            &flags::FlagTarget::User(f.owner.clone()),
            false,
            &f.owner,
        )
        .await
        .unwrap();
        let after = post(f, &key, "tools/list", json!({})).await;
        assert_eq!(before.to_string(), after.to_string());
        assert_eq!(
            off.to_string(),
            post(f, &key, "tools/call", search).await.to_string()
        );
        assert_eq!(
            call.to_string(),
            post(f, &key, "tools/call", ordinary).await.to_string()
        );
    }
    #[tokio::test]
    async fn external_agent_key_reaches_only_its_granted_service() {
        let fx = setup_cma_fixture("programs_scoped", false).await;
        let f = &fx.f;
        enable(f).await;
        let hidden = MockServer::start().await;
        connect_generic_proxy(&f.state, &f.owner, "private-board", &hidden.uri()).await;
        let created = crate::services::key_service::create_api_key(
            &f.state.db,
            &f.owner,
            "Scoped test",
            "proxy",
            None,
            None,
            Some(std::slice::from_ref(&fx.connection_id)),
            None,
            Some(false),
            Some(false),
            Some(true),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let key = &created.full_key;
        let list = post(f, key, "tools/list", json!({})).await;
        assert!(
            list["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["name"] == programs::NAME)
        );
        assert!(!list.to_string().contains("private-board__"));
        let search = post(
            f,
            key,
            "tools/call",
            json!({"name":"nyx__search_tools","arguments":{"query":"private-board"}}),
        )
        .await;
        assert!(!search.to_string().contains("private-board__"));
        Mock::given(method("GET"))
            .and(path("/api/v1/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"agents":[3,7]})))
            .expect(1)
            .mount(&fx.server)
            .await;
        let value = run(
            f,
            key,
            json!({"code":"return (await nyx.cma.get_api_v1_agents({})).agents"}),
            true,
        )
        .await;
        assert_eq!(value["value"], json!([3, 7]), "{value}");
        for source in [
            "return await nyx.private_board.request({method:'GET',path:'/status'})",
            "return await nyx.call('private-board__request',{method:'GET',path:'/status'})",
            "return await request('private-board__request',{})",
        ] {
            let out = run(f, key, json!({"code":source}), false).await;
            assert_eq!(out["status"], "error", "{out}");
        }
        let large = run(f, key, json!({"code":"return 'x'.repeat(16000)"}), false).await;
        assert_eq!(large["value"].as_str().map(str::len), Some(16000));
        assert!(large.get("truncated").is_none());
        assert!(hidden.received_requests().await.unwrap().is_empty());
        assert_eq!(fx.server.received_requests().await.unwrap().len(), 1);
    }
}
