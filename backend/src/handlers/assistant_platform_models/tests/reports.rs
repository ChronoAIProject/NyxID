use super::*;
use crate::services::{
    billing::{BillingIngress, route_inventory::BillingRoutePolicy},
    guild::requester,
};

#[tokio::test]
async fn late_report_uses_only_its_admitted_platform_model() {
    Box::pin(report(false)).await;
}

#[tokio::test]
async fn late_report_uses_only_its_admitted_personal_model() {
    Box::pin(report(true)).await;
}

async fn report(personal: bool) {
    let (state, _, platform, _) = setup().await;
    set_person_approvals(&state, PERSON, false).await;
    let (source, server) = if personal {
        own_models::enable(&state).await;
        let server = MockServer::start().await;
        let token = uuid::Uuid::new_v4().to_string();
        let (_, model) = own_models::custom(&state, &server, &token).await;
        Mock::given(method("POST")).and(path("/v1/chat/completions"))
            .and(wiremock::matchers::header("authorization",format!("Bearer {token}")))
            .and(wiremock::matchers::body_partial_json(json!({"model":"team/model-A","stream":false})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"response","model":"team/model-A",
                "choices":[{"index":0,"message":{"content":"answer","role":"assistant"},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6}})))
            .expect(1).mount(&server).await;
        let row = engine::begin_turn(&state.db, PERSON, &start(&model), &state.encryption_keys)
            .await
            .unwrap();
        (row, server)
    } else {
        (platform, provider(1).await)
    };
    let model = source.model.clone();
    let (state, row, service) = Box::pin(requester::tests::late_report(state, source)).await;
    assert_eq!(row.model, model);
    let key =
        credentials::load_for_conversation(&state.db, &state.encryption_keys, PERSON, &row.id)
            .await
            .unwrap()
            .unwrap();
    adapter::activate_bridge(&state.db, &row, &capabilities())
        .await
        .unwrap();
    let handle = row
        .active_turn
        .as_ref()
        .unwrap()
        .platform_model_context
        .as_deref()
        .unwrap();
    let gateway = Router::new()
        .route(
            "/api/v1/llm/gateway/v1/{*path}",
            axum::routing::any(crate::handlers::llm_gateway::gateway_request).layer(
                axum::Extension(BillingRoutePolicy::Metered(BillingIngress::LlmGateway)),
            ),
        )
        .with_state(state.clone());
    let api_key =
        crate::services::key_service::get_api_key(&state.db, PERSON, &row.credential_api_key_id)
            .await
            .unwrap();
    let auth = Box::pin(crate::mw::auth::api_key_auth_user(
        &state.db, &api_key, None, None, None,
    ))
    .await
    .unwrap();
    for (method, path) in [
        (Method::GET, "/api/v1/users/me"),
        (Method::POST, "/api/v1/proxy/provider/v1/responses"),
        (Method::GET, "/api/v1/llm/gateway/v1/chat/completions"),
        (
            Method::POST,
            "/api/v1/llm/gateway/v1/assistant-model-context",
        ),
        (Method::POST, "/api/v1/llm/gateway/v1/responses"),
    ] {
        assert!(matches!(
            auth.ensure_conversation_key_route_if_enabled_with_method(&state.db, &method, path)
                .await,
            Err(AppError::AssistantTurnRequired)
        ));
    }
    let manifest = || {
        Request::get("/api/v1/llm/gateway/v1/assistant-model-context")
            .header("authorization", format!("Bearer {}", key.raw_key.as_str()))
            .header(adapter::CONTEXT_HEADER, handle)
            .body(Body::empty())
            .unwrap()
    };
    let reply = gateway.clone().oneshot(manifest()).await.unwrap();
    assert!(reply.status().is_success(), "context {}", reply.status());
    let call = |id: &str| request(&key, &row, id, &uuid::Uuid::new_v4().to_string());
    for id in ["pool:other", "unrelated", "nyxid/other"] {
        assert!(
            gateway
                .clone()
                .oneshot(call(id))
                .await
                .unwrap()
                .status()
                .is_client_error()
        );
    }
    let mut wrong = call(&model);
    wrong.headers_mut().remove(adapter::CONTEXT_HEADER);
    assert!(
        gateway
            .clone()
            .oneshot(wrong)
            .await
            .unwrap()
            .status()
            .is_client_error()
    );
    let sender = if personal {
        gateway.clone()
    } else {
        // Substitute the loopback provider in the platform executor only.
        router(
            state.clone(),
            Arc::new(execution::Runtime::mocked(&server.uri())),
        )
    };
    let mut generation = call(&model);
    *generation.body_mut() = Body::from(
        json!({
            "model":model,"messages":[{"role":"user","content":"report the result"}],
            "max_tokens":128, "tools":[{"type":"function","function":{
                "name":"unrelated_tool","description":"Unavailable",
                "parameters":{"type":"object","properties":{}}}}]
        })
        .to_string(),
    );
    let response = sender.oneshot(generation).await.unwrap();
    assert!(
        response.status().is_success(),
        "completion {}",
        response.status()
    );
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["model"],
        model
    );
    let sent = server.received_requests().await.unwrap();
    assert_eq!(sent.len(), 1);
    assert!(
        !sent[0]
            .body_json::<Value>()
            .unwrap()
            .to_string()
            .contains("unrelated_tool")
    );
    requester::before_publish(&state, &row).await.unwrap();
    let result = engine::TurnResult {
        text: "Finished".into(),
        session_id: None,
        response_id: None,
        error: None,
    };
    Box::pin(engine::finish_turn(
        &state.db,
        &row,
        &row.credential_api_key_id,
        &uuid::Uuid::new_v4().to_string(),
        &result,
    ))
    .await
    .unwrap();
    assert!(
        gateway
            .oneshot(manifest())
            .await
            .unwrap()
            .status()
            .is_client_error()
    );
    server.verify().await;
    service.abort();
    cleanup(&state).await;
}
