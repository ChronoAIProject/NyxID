use super::*;
use crate::services::{
    assistant_platform_model::own, assistant_team_service as team, unified_key_service as keys,
};

pub(super) async fn enable(state: &AppState) {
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

pub(super) async fn custom(state: &AppState, server: &MockServer, token: &str) -> (String, String) {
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

async fn specialist_tools(state: &AppState) -> MockServer {
    use crate::{
        models::assistant_settings::{AccessMode, AssistantSettings},
        services::feature_flag_service as flags,
    };
    let db = &state.db;
    flags::set_platform_override(
        db,
        flags::NYXAGENT_ENGINE_FLAG_KEY,
        &flags::FlagTarget::Global,
        true,
        PERSON,
    )
    .await
    .unwrap();
    db.collection(crate::models::assistant_settings::COLLECTION_NAME)
        .replace_one(
            doc! {"_id": PERSON},
            AssistantSettings {
                access_mode: AccessMode::Autopilot,
                ..AssistantSettings::defaults(PERSON)
            },
        )
        .upsert(true)
        .await
        .unwrap();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/capabilities"))
        .respond_with(ResponseTemplate::new(200).set_body_json(capabilities()))
        .mount(&server)
        .await;
    db.collection::<Document>("downstream_services")
        .update_one(
            doc! {"slug":engine::SERVICE_SLUG},
            doc! {"$set":{"base_url":server.uri()}},
        )
        .await
        .unwrap();
    server
}

#[tokio::test]
async fn spawn_subagent_checks_live_models_and_grants_before_creating_the_home() {
    use crate::{
        handlers::assistant_team::execute_tool, services::assistant_acknowledgement_service as acks,
    };
    let (state, plan, row, _) = setup().await;
    let db = &state.db;
    enable(&state).await;
    let server = specialist_tools(&state).await;
    let (connection, personal) = custom(&state, &server, &uuid::Uuid::new_v4().to_string()).await;
    let chat = acks::for_key(db, PERSON, Some(&row.credential_api_key_id))
        .await
        .unwrap()
        .unwrap();
    let spawn = async |name: &str, model: &str, services: &[&str]| {
        let args = json!({"name":name,"description":"Research","model":model,"services":services});
        execute_tool(&state, &chat, "nyxid__spawn_subagent", &args).await
    };
    let choices = async || {
        let (result, error) = execute_tool(
            &state,
            &chat,
            "nyxid__list_subagents",
            &json!({"include_models":true}),
        )
        .await;
        assert!(!error, "{result}");
        result["personal_models"].clone()
    };
    let available = choices().await;
    assert_eq!(available[0]["connection_id"], connection);
    assert_eq!(available[0]["models"][0]["id"], personal);
    assert!(available[0].get("declaration").is_none());
    let platform = plan.model.public_id.as_str();
    for (name, model, grant) in [
        ("platform", platform, platform),
        ("personal", personal.as_str(), connection.as_str()),
    ] {
        let (result, error) = spawn(name, model, &[grant]).await;
        assert!(!error, "{result}");
        let agent = team::specialist(db, PERSON, name).await.unwrap();
        assert_eq!(agent.model, model);
        let home = db
            .collection::<AssistantConversation>(
                crate::models::assistant_conversation::COLLECTION_NAME,
            )
            .find_one(doc! {"_id":agent.home_conversation_id.unwrap()})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(home.model, model);
        if name == "personal" {
            let card = db
                .collection::<Document>("assistant_acknowledgements")
                .find_one(doc! {
                    "conversation_id": &chat.conversation_id,
                    "tool_name": "nyxid__spawn_subagent",
                    "arguments_digest": acks::arguments_digest(&json!({
                        "name": name, "description": "Research", "model": model, "services": [grant]
                    })),
                })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                card.get_str("summary").unwrap(),
                "Create a specialist\nName · personal\nModel · team/model-A\nService · Custom model"
            );
            assert_eq!(
                agent.grants.service_ids.as_slice(),
                std::slice::from_ref(&connection)
            );
        }
    }
    for (name, model) in [
        ("missing", "nyxid/nonexistent"),
        ("no-connection", personal.as_str()),
    ] {
        let (result, error) = spawn(name, model, &[]).await;
        assert!(error, "{result}");
        assert_eq!(result["error"], "model_unavailable", "{result}");
        assert_eq!(result["error_code"], 12103);
    }
    db.collection::<Document>("feature_flag_overrides")
        .delete_one(doc! {"flag_key":own::FLAG})
        .await
        .unwrap();
    assert!(choices().await.is_null());
    let (result, error) = spawn("disabled", &personal, &[&connection]).await;
    assert!(error, "{result}");
    assert_eq!(result["error"], "model_unavailable", "{result}");
    assert_eq!(
        db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
            .count_documents(team::live_specialists_filter(PERSON))
            .await
            .unwrap(),
        2
    );
    cleanup(&state).await;
}

#[tokio::test]
async fn personal_specialist_platform_models_use_live_picker_authority_and_exact_grants() {
    use crate::{
        handlers::assistant_team::execute_tool, services::assistant_acknowledgement_service as acks,
    };
    let (state, plan, row, _) = setup().await;
    let db = &state.db;
    let server = specialist_tools(&state).await;
    let chat = acks::for_key(db, PERSON, Some(&row.credential_api_key_id))
        .await
        .unwrap()
        .unwrap();
    let models = db.collection::<Document>(crate::models::platform_model::COLLECTION_NAME);
    let model = plan.model.public_id.as_str();
    let offering = plan.offering.id.as_str();
    models
        .update_one(
            doc! {"_id":&plan.model.id},
            doc! {"$set":{"display_name":" Gemini 4\n Carbon\u{202e} "}},
        )
        .await
        .unwrap();
    let choices = async || {
        let (result, error) = execute_tool(
            &state,
            &chat,
            "nyxid__list_subagents",
            &json!({"include_models":true}),
        )
        .await;
        assert!(!error, "{result}");
        assert!(result.get("personal_models").is_none());
        result["platform_models"].clone()
    };
    assert_eq!(
        engine::card_model_label(db, PERSON, "nyxid/missing").await,
        "NyxID model"
    );
    server.reset().await;
    assert!(choices().await.is_null());
    Mock::given(method("GET"))
        .and(path("/v1/capabilities"))
        .respond_with(ResponseTemplate::new(200).set_body_json(capabilities()))
        .mount(&server)
        .await;
    assert_eq!(
        choices().await,
        json!([{"id":model, "label":"Gemini 4 Carbon", "billing_service_id":offering}])
    );
    let (plain, error) = execute_tool(&state, &chat, "nyxid__list_subagents", &json!({})).await;
    assert!(!error && plain.get("platform_models").is_none(), "{plain}");
    let mut invocation = chat.clone();
    invocation.invocation_controlled = true;
    let (excluded, _) = execute_tool(
        &state,
        &invocation,
        "nyxid__list_subagents",
        &json!({"include_models":true}),
    )
    .await;
    assert!(excluded.get("platform_models").is_none());

    let spawn = async |name: &str| {
        execute_tool(
            &state,
            &chat,
            "nyxid__spawn_subagent",
            &json!({"name":name,"description":"Research","model":model}),
        )
        .await
    };
    let (result, error) = spawn("carbon").await;
    assert!(!error, "{result}");
    let agent = team::specialist(db, PERSON, "carbon").await.unwrap();
    assert_eq!(agent.model, model);
    assert_eq!(agent.grants.platform_service_ids, [offering]);
    assert!(agent.grants.service_ids.is_empty());
    adapter::validate_selection(db, PERSON, &agent, model, false)
        .await
        .unwrap();
    let card = db
        .collection::<Document>("assistant_acknowledgements")
        .find_one(
            doc! {"conversation_id":&chat.conversation_id,"tool_name":"nyxid__spawn_subagent"},
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        card.get_str("summary").unwrap(),
        "Create a specialist\nName · carbon\nModel · Gemini 4 Carbon"
    );

    let (result, error) = execute_tool(
        &state,
        &chat,
        "nyxid__spawn_subagent",
        &json!({"name":"editor","description":"Editing","account_read":true}),
    )
    .await;
    assert!(!error, "{result}");
    let update = async || {
        execute_tool(
            &state,
            &chat,
            "nyxid__update_subagent",
            &json!({"subagent":"editor","description":"Research","model":model}),
        )
        .await
    };
    models
        .update_one(
            doc! {"_id":&plan.model.id},
            doc! {"$set":{"entitlements.all_people":false}},
        )
        .await
        .unwrap();
    assert!(choices().await.is_null());
    assert_eq!(
        engine::card_model_label(db, PERSON, model).await,
        "NyxID model"
    );
    for (result, error) in [spawn("revoked").await, update().await] {
        assert!(error, "{result}");
        assert_eq!(result["error"], "model_unavailable", "{result}");
        assert_eq!(result["error_code"], 12103);
    }
    assert!(team::specialist(db, PERSON, "revoked").await.is_err());
    let editor = team::specialist(db, PERSON, "editor").await.unwrap();
    assert_eq!(editor.description, "Editing");
    assert!(editor.grants.platform_service_ids.is_empty());
    models
        .update_one(
            doc! {"_id":&plan.model.id},
            doc! {"$set":{"entitlements.all_people":true}},
        )
        .await
        .unwrap();
    let agents = db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME);
    agents
        .update_one(
            doc! {"_id": &editor.id},
            doc! {"$set":{"operation_scopes":{(offering):{"revision":1_i64,"operations":[]}}}},
        )
        .await
        .unwrap();
    let (result, error) = update().await;
    assert!(error && result["error"] == "model_unavailable", "{result}");
    let unchanged = team::specialist(db, PERSON, "editor").await.unwrap();
    assert_eq!(unchanged.description, "Editing");
    assert!(unchanged.grants.platform_service_ids.is_empty());
    agents
        .update_one(
            doc! {"_id": &editor.id},
            doc! {"$set":{"operation_scopes":{}}},
        )
        .await
        .unwrap();
    let (result, error) = update().await;
    assert!(!error, "{result}");
    let editor = team::specialist(db, PERSON, "editor").await.unwrap();
    assert!(editor.grants.account_read);
    assert_eq!(editor.grants.platform_service_ids, [offering]);
    assert_eq!(editor.model, model);
    adapter::validate_selection(db, PERSON, &editor, model, false)
        .await
        .unwrap();
    let home = db
        .collection::<AssistantConversation>(crate::models::assistant_conversation::COLLECTION_NAME)
        .find_one(doc! {"_id":editor.home_conversation_id.unwrap()})
        .await
        .unwrap()
        .unwrap();
    let key = db
        .collection::<crate::models::api_key::ApiKey>(crate::models::api_key::COLLECTION_NAME)
        .find_one(doc! {"_id":home.credential_api_key_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(key.allowed_platform_service_ids, [offering]);

    let offerings = db.collection::<Document>("downstream_services");
    offerings
        .update_one(doc! {"_id":offering}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert!(choices().await.is_null());
    let (result, error) = spawn("inactive").await;
    assert!(error && result["error"] == "model_unavailable", "{result}");
    offerings
        .update_one(doc! {"_id":offering}, doc! {"$set":{"is_active":true}})
        .await
        .unwrap();
    assert!(choices().await.is_array());
    db.collection::<Document>("feature_flag_overrides")
        .delete_one(doc! {"flag_key":registry::FLAG})
        .await
        .unwrap();
    assert!(choices().await.is_null());
    assert_eq!(
        engine::card_model_label(db, PERSON, model).await,
        "NyxID model"
    );
    cleanup(&state).await;
}

#[tokio::test]
async fn own_models_respect_live_catalog_key_eligibility() {
    use crate::models::downstream_service::{
        PlatformKeyAudience, PlatformKeyConfig, test_helpers::dummy_service,
    };
    use crate::services::{inference_service, platform_key_service};

    let (state, _, _, _) = setup().await;
    enable(&state).await;
    let db = &state.db;
    let agent = team::ensure_nyxbot(db, PERSON).await.unwrap();
    let catalog = db.collection::<DownstreamService>("downstream_services");
    let mut provider = dummy_service();
    provider.slug = "llm-openai".into();
    provider.auth_method = "bearer".into();
    provider.credential_encrypted = uuid::Uuid::new_v4().as_bytes().to_vec();
    provider.platform_key = Some(PlatformKeyConfig {
        enabled: true,
        audience: PlatformKeyAudience::Public,
        ..Default::default()
    });
    provider.inference = inference_service::default_inference(&provider.slug);
    assert!(
        platform_key_service::available(db, &provider, PERSON)
            .await
            .unwrap()
    );
    catalog.insert_one(&provider).await.unwrap();

    let mut ordinary = dummy_service();
    ordinary.id = "ordinary".into();
    ordinary.slug = "llm-anthropic".into();
    let mut legacy = bson::to_document(&ordinary).unwrap();
    legacy.insert("inference", doc! {"wire_protocol":"anthropic_messages"});
    db.collection::<Document>("downstream_services")
        .insert_one(legacy)
        .await
        .unwrap();
    let mut operated = provider.clone();
    operated.id = "operated".into();
    operated.slug = "operator-model".into();
    operated.inference = inference_service::default_inference("llm-deepseek");
    catalog.insert_one(&operated).await.unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let mut connection = test_utils::test_user_service(
        &id,
        PERSON,
        "model-key",
        "endpoint",
        Some(&operated.id),
        Some("node"),
    );
    connection.api_key_id = Some("key".into());
    connection.auth_method = "bearer".into();
    db.collection::<Document>("user_api_keys")
        .insert_one(doc! {"_id":"key","user_id":PERSON,"status":"active"})
        .await
        .unwrap();
    db.collection("user_endpoints")
        .insert_one(test_utils::test_user_endpoint(
            "endpoint",
            PERSON,
            "Model",
            "https://model.example.test",
            None,
            Some(&operated.id),
        ))
        .await
        .unwrap();
    db.collection("user_services")
        .insert_one(connection)
        .await
        .unwrap();
    let declaration: own::Declaration = serde_json::from_value(json!({
        "protocol":"openai_completions","models":["team/model-A"]
    }))
    .unwrap();
    own::save(db, PERSON, &id, declaration.clone())
        .await
        .unwrap();
    let list = serde_json::to_value(own::list(db, PERSON, &agent, None).await.unwrap()).unwrap();
    let entry = list
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["slug"] == operated.slug)
        .unwrap();
    let model = entry["connections"][0]["models"][0]["id"].as_str().unwrap();
    own::resolve(db, PERSON, model).await.unwrap();

    catalog
        .update_one(
            doc! {"_id":&operated.id},
            doc! {"$set":{"inference.accepts_own_keys":false}},
        )
        .await
        .unwrap();
    let list = serde_json::to_value(own::list(db, PERSON, &agent, None).await.unwrap()).unwrap();
    let providers = list.as_array().unwrap();
    assert!(providers.iter().any(|p| p["slug"] == ordinary.slug));
    assert!(providers.iter().any(|p| p["slug"] == provider.slug));
    assert!(providers.last().unwrap()["slug"].is_null());
    assert!(!providers.iter().any(|p| p["slug"] == operated.slug));
    assert!(matches!(
        own::resolve(db, PERSON, model).await,
        Err(AppError::AssistantModelUnavailable)
    ));
    assert!(matches!(
        own::save(db, PERSON, &id, declaration).await,
        Err(AppError::AssistantModelUnavailable)
    ));
    cleanup(&state).await;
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
async fn chatgpt_subscription_exact_connection_streams_tools_and_bills_as_user_owned() {
    use crate::services::{inference_service, provider_service, user_api_key_service};
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let (state, _, _, _) = setup().await;
    enable(&state).await;
    set_person_approvals(&state, PERSON, false).await;
    let db = &state.db;
    let server = MockServer::start().await;
    let account = uuid::Uuid::new_v4().to_string();
    let claims = URL_SAFE_NO_PAD.encode(
        json!({"https://api.openai.com/auth":{
            "chatgpt_account_id":account
        }})
        .to_string(),
    );
    let token = format!("e30.{claims}.sig");
    let (connection, _) = custom(&state, &server, &uuid::Uuid::new_v4().to_string()).await;
    provider_service::seed_default_providers(db, &state.encryption_keys)
        .await
        .unwrap();
    let providers = db.collection::<Document>("provider_configs");
    let provider = providers
        .find_one_and_update(
            doc! {"slug":"openai-codex"},
            doc! {"$set":{"token_url":format!("{}/oauth/token", server.uri())}},
        )
        .await
        .unwrap()
        .unwrap();
    let provider_id = provider.get_str("_id").unwrap();
    Mock::given(method("POST")).and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token":token, "expires_in":3600, "refresh_token": uuid::Uuid::new_v4().to_string()
        }))).expect(1).mount(&server).await;
    let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
    catalog.provider_config_id = Some(provider_id.into());
    catalog.slug = "llm-openai-codex".into();
    catalog.base_url = format!("{}/backend-api/codex", server.uri());
    catalog.inference = inference_service::default_inference(&catalog.slug);
    db.collection::<DownstreamService>("downstream_services")
        .insert_one(&catalog)
        .await
        .unwrap();
    let services = db.collection::<Document>("user_services");
    let service = services
        .find_one(doc! {"_id":&connection})
        .await
        .unwrap()
        .unwrap();
    let grant = uuid::Uuid::new_v4().to_string();
    db.collection::<Document>("user_api_keys").update_one(
        doc!{"_id":service.get_str("api_key_id").unwrap()},
        doc!{"$set":{"connection_id":&grant, "provider_config_id":provider_id, "credential_type":"oauth2","status":"pending"}}
    ).await.unwrap();
    let old = URL_SAFE_NO_PAD.encode(json!({"exp":1}).to_string());
    user_api_key_service::write_oauth_tokens_to_key(
        db,
        &state.encryption_keys,
        &grant,
        &format!("e30.{old}.sig"),
        Some(&uuid::Uuid::new_v4().to_string()),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    services
        .update_one(
            doc! {"_id":&connection},
            doc! {
                "$set":{"catalog_service_id":&catalog.id, "slug":"my-subscription"},
                "$unset":{"own_model":""}
            },
        )
        .await
        .unwrap();
    db.collection::<Document>("user_endpoints")
        .update_one(
            doc! {"_id":service.get_str("endpoint_id").unwrap()},
            doc! {"$set":{"catalog_service_id":&catalog.id,"url":&catalog.base_url}},
        )
        .await
        .unwrap();
    let agent = team::ensure_nyxbot(db, PERSON).await.unwrap();
    let list = serde_json::to_value(own::list(db, PERSON, &agent, None).await.unwrap()).unwrap();
    let provider = list
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["slug"] == catalog.slug)
        .unwrap();
    let choice = &provider["connections"][0];
    assert_eq!(choice["id"], connection);
    assert_eq!(choice["declaration"]["tools"], true);
    let model = choice["models"][0]["id"].as_str().unwrap();
    let native = &choice["models"][0]["name"];
    let completion = json!({"type":"response.completed","response":{
        "status":"completed","model":native,"error":null,
        "output":[{"type":"function_call","call_id":"call_one","name":"lookup","arguments":"{}"}],
        "usage":{"input_tokens":4,"output_tokens":2,"total_tokens":6}
    }});
    Mock::given(method("POST"))
        .and(path("/backend-api/codex/responses"))
        .and(wiremock::matchers::header(
            "authorization",
            format!("Bearer {token}"),
        ))
        .and(wiremock::matchers::header(
            "chatgpt-account-id",
            account.as_str(),
        ))
        .and(wiremock::matchers::header("originator", "codex_cli_rs"))
        .and(wiremock::matchers::header("accept", "text/event-stream"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!("event: response.completed\ndata: {completion}\n\n"),
            "text/event-stream",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let row = engine::begin_turn(db, PERSON, &start(model), &state.encryption_keys)
        .await
        .unwrap();
    let credential =
        credentials::load_for_conversation(db, &state.encryption_keys, PERSON, &row.id)
            .await
            .unwrap()
            .unwrap();
    adapter::activate_bridge(db, &row, &capabilities())
        .await
        .unwrap();
    // Exercise the gateway middleware and AuthUser extractor before personal dispatch.
    let app = crate::handlers::curation_tests::router(&state);
    let mut req = request(&credential, &row, model, &uuid::Uuid::new_v4().to_string());
    *req.body_mut() = Body::from(json!({"model":model,"stream":true,
        "stream_options":{"include_usage":true},"max_tokens":128,
        "messages":[{"role":"system","content":"instructions"},{"role":"user","content":"hello"}],
        "tools":[{"type":"function","function":{"name":"lookup","description":"lookup",
            "parameters":{"type":"object","properties":{}}}}]
    }).to_string());
    let response = app.oneshot(req).await.unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(text.contains("call_one") && text.contains("tool_calls") && text.contains("[DONE]"));
    let sent = server.received_requests().await.unwrap()[1]
        .body_json::<Value>()
        .unwrap();
    assert_eq!(sent["model"], *native);
    assert_eq!(sent["instructions"], "instructions");
    assert_eq!(sent["stream"], true);
    assert_eq!(sent["store"], false);
    assert_eq!(sent["tools"][0]["name"], "lookup");
    for field in [
        "stream_options",
        "max_tokens",
        "max_completion_tokens",
        "max_output_tokens",
    ] {
        assert!(sent.get(field).is_none());
    }
    let meters = db.collection::<Document>("usage_meter");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while meters
            .count_documents(doc! {"user_service_id":&connection,
                "token_breakdown.prompt_tokens":4,"token_breakdown.completion_tokens":2,
                "wallet_id":null, "model_tariff":null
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
    use crate::services::job_health::metrics;
    let scrape = metrics::render(&state.jobs, false);
    metrics::assert_phase_counts(
        &scrape,
        &[
            "model_auth",
            "model_admission",
            "model_to_headers",
            "model_mark_forwarded",
            "model_accept",
            "model_relay",
            "model_complete",
            "model_settle",
        ],
        1,
    );
    for phase in [
        "model_auth",
        "model_admission",
        "model_to_headers",
        "model_mark_forwarded",
        "model_accept",
    ] {
        assert!(metrics::phase_commands(&scrape, phase) > 0, "{phase}");
    }
    let commands = |phase| metrics::phase_commands(&scrape, phase);
    let resolution = commands("connection_resolution");
    assert!(resolution > 0);
    // Gateway checks precede exact connection resolution, all inside model_route.
    assert!(commands("model_route") > resolution);
    let seconds = |phase: &str| {
        let label = format!(r#"nyxid_assistant_phase_seconds_sum{{phase="{phase}"}} "#);
        scrape
            .lines()
            .find_map(|line| line.strip_prefix(&label))
            .unwrap()
            .parse::<f64>()
            .unwrap()
    };
    assert!(seconds("model_route") >= seconds("connection_resolution"));
    // Only sum sequential stages. Credential loading and the forwarding write
    // are already inside their respective parents.
    let stages = [
        "model_route",
        "model_request_prepare",
        "assistant_check",
        "model_approval",
        "model_identity",
        "billing_admission",
        "model_dispatch_prepare",
    ];
    metrics::assert_phase_counts(&scrape, &stages, 1);
    assert_eq!(
        commands("model_admission"),
        stages.into_iter().map(commands).sum::<u64>()
    );
    assert_eq!(
        commands("model_to_headers"),
        commands("model_admission") + commands("model_headers")
    );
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
