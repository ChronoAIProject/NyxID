use super::*;
use crate::services::{
    assistant_platform_model::own, assistant_team_service as team, unified_key_service as keys,
};

async fn enable(state: &AppState) {
    for flag in [
        own::FLAG,
        crate::services::feature_flag_service::HOSTED_CONNECT_INTENT_FLAG_KEY,
    ] {
        state.db.collection::<Document>("feature_flag_overrides").insert_one(doc!{
            "_id":uuid::Uuid::new_v4().to_string(),"org_user_id":null,"flag_key":flag,"target_kind":"global","target_key":null,
            "enabled":true,"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now(),"updated_by":PERSON
        }).await.unwrap();
    }
}

async fn custom(state: &AppState, server: &MockServer, token: &str) -> (String, String) {
    let created = keys::create_key(
        &state.db,
        &state.encryption_keys,
        PERSON,
        PERSON,
        None,
        Some(&format!("{}/v1", server.uri())),
        token,
        "Custom model",
        None,
        Some("bearer"),
        None,
        None,
        None,
        None,
        keys::OpenApiSpecUrlInput::Inherit,
        None,
        false,
        keys::OauthClientCredentialsInput::None,
        false,
    )
    .await
    .unwrap();
    let id = created.service.id;
    state
        .db
        .collection::<Document>("user_services")
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"own_model":{
                "models":["team/model-A"],"protocol":"openai_completions","tools":true
            }}},
        )
        .await
        .unwrap();
    let agent = team::ensure_nyxbot(&state.db, PERSON).await.unwrap();
    let list =
        serde_json::to_value(own::list(&state.db, PERSON, &agent, None).await.unwrap()).unwrap();
    let model = list.as_array().unwrap().last().unwrap()["connections"][0]["models"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    (id, model)
}

#[tokio::test]
async fn own_models_flag_off_catalog_protocol_and_excluded_lanes() {
    let (state, _, _, _) = setup().await;
    let mut agent = team::ensure_nyxbot(&state.db, PERSON).await.unwrap();
    assert!(
        own::list(&state.db, PERSON, &agent, None)
            .await
            .unwrap()
            .is_none()
    );
    enable(&state).await;
    let mut service = crate::models::downstream_service::test_helpers::dummy_service();
    service.slug = "new-inference-provider".into();
    service.id = uuid::Uuid::new_v4().to_string();
    service.visibility = "public".into();
    service.is_active = true;
    service.platform_key = None;
    service.inference =
        Some(serde_json::from_value(json!({"wire_protocol":"anthropic_messages"})).unwrap());
    state
        .db
        .collection::<DownstreamService>("downstream_services")
        .insert_one(service)
        .await
        .unwrap();
    let list =
        serde_json::to_value(own::list(&state.db, PERSON, &agent, None).await.unwrap()).unwrap();
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .any(|p| p["slug"] == "new-inference-provider" && p["connections"] == json!([]))
    );
    let server = MockServer::start().await;
    let (connection, model) = custom(&state, &server, &uuid::Uuid::new_v4().to_string()).await;
    assert!(
        adapter::validate_selection(&state.db, PERSON, &agent, &model, true)
            .await
            .is_err()
    );
    agent.kind = crate::models::assistant_agent::AgentKind::Specialist;
    assert!(
        adapter::validate_selection(&state.db, PERSON, &agent, &model, false)
            .await
            .is_err()
    );
    agent.grants.service_ids.push(connection);
    adapter::validate_selection(&state.db, PERSON, &agent, &model, false)
        .await
        .unwrap();
    for different_owner in ["shared-owner", "organization", "automation-payer"] {
        agent.user_id = different_owner.into();
        assert!(matches!(
            adapter::validate_selection(&state.db, PERSON, &agent, &model, false).await,
            Err(AppError::AssistantModelUnavailable)
        ));
    }
    cleanup(&state).await;
}

#[tokio::test]
async fn own_models_proxy_uses_exact_key_meters_without_tariff_and_refuses_revocation() {
    let (state, _, _, _) = setup().await;
    enable(&state).await;
    set_person_approvals(&state, PERSON, false).await;
    let server = MockServer::start().await;
    let token = uuid::Uuid::new_v4().to_string();
    let (connection, model) = custom(&state, &server, &token).await;
    Mock::given(method("POST")).and(path("/v1/chat/completions"))
        .and(wiremock::matchers::header("authorization",format!("Bearer {token}")))
        .and(wiremock::matchers::body_partial_json(json!({"model":"team/model-A","stream":false})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"response","model":"team/model-A",
            "choices":[{"index":0,"message":{"content":"answer","role":"assistant"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6}}))).expect(1).mount(&server).await;
    let row = engine::begin_turn(&state.db, PERSON, &start(&model), &state.encryption_keys)
        .await
        .unwrap();
    let credential =
        credentials::load_for_conversation(&state.db, &state.encryption_keys, PERSON, &row.id)
            .await
            .unwrap()
            .unwrap();
    adapter::activate_bridge(&state.db, &row, &capabilities())
        .await
        .unwrap();
    let app = router(
        state.clone(),
        Arc::new(execution::Runtime::mocked(&server.uri())),
    );
    let call = || request(&credential, &row, &model, &uuid::Uuid::new_v4().to_string());
    let response = app.clone().oneshot(call()).await.unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["model"],
        model
    );
    // Proxy settlement completes asynchronously after the body is delivered.
    let meters = state.db.collection::<Document>("usage_meter");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while meters
            .count_documents(doc! {
                "user_service_id":&connection,"$or":[{"reported_model":"team/model-A"},{"model":"team/model-A"}],
                "token_breakdown.prompt_tokens":4,"token_breakdown.completion_tokens":2,
                "wallet_id":null,"model_tariff":null
            })
            .await
            .unwrap()
            != 1
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        meters
            .count_documents(doc! {"user_service_id":&connection})
            .await
            .unwrap(),
        1
    );
    let services = state.db.collection::<Document>("user_services");
    let service = services
        .find_one(doc! {"_id":&connection})
        .await
        .unwrap()
        .unwrap();
    state
        .db
        .collection::<Document>("user_api_keys")
        .update_one(
            doc! {"_id":service.get_str("api_key_id").unwrap()},
            doc! {"$inc":{"credential_epoch":1_i64}},
        )
        .await
        .unwrap();
    assert!(
        !app.clone()
            .oneshot(call())
            .await
            .unwrap()
            .status()
            .is_success()
    );
    services
        .update_one(doc! {"_id":connection}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert!(!app.oneshot(call()).await.unwrap().status().is_success());
    assert!(own::resolve(&state.db, PERSON, &model).await.is_err());
    cleanup(&state).await;
}
