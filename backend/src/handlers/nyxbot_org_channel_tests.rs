//! Exercises the existing provider protocol with independent org execution identity.
use super::*;
use crate::services::assistant_team_service as team;
use crate::services::{feature_flag_service as flags, org_channel_service as org};

#[path = "nyxbot_org_context_tests.rs"]
mod context_2187;
#[path = "nyxbot_org_dm_continuity_tests.rs"]
mod dm_continuity_2641;

#[path = "nyxbot_org_followed_guest_tests.rs"]
mod enrolled_follow;

#[tokio::test]
async fn org_channel_transport_moves_wait_for_member_and_guest_execution_actors() {
    let (state, _, server) = setup("org_channel_move_active_actors").await;
    let (row, _, _, org_id) = org_channel(&state, false).await;
    let member_id = Uuid::new_v4().to_string();
    let binding = row.org_specialist.as_ref().unwrap();
    let conversations = state
        .db
        .collection::<bson::Document>("assistant_conversations");
    for (field, actor) in [
        ("reply_channel", member_id.as_str()),
        ("channel", org_id.as_str()),
    ] {
        let id = Uuid::new_v4().to_string();
        conversations
            .insert_one(doc! {"_id":&id,"user_id":actor,
                "active_turn":{"started_at":bson::DateTime::now()},
                field:{"nyxbot_channel_id":&row.id,"org_execution":{
                    "org_id":&org_id,"revision":"retired-binding"}}
            })
            .await
            .unwrap();
        assert!(!channel_answering(&state, &row).await.unwrap());
        conversations
            .update_one(
                doc! {"_id":&id},
                doc! {"$set":{
                    format!("{field}.org_execution.revision"):&binding.revision
                }},
            )
            .await
            .unwrap();
        assert!(channel_answering(&state, &row).await.unwrap(), "{field}");
        conversations
            .update_one(
                doc! {"_id":&id},
                doc! {"$set":{
                    "active_turn.started_at":bson::DateTime::from_chrono(Utc::now()
                        - ChronoDuration::seconds(engine::ACTIVE_TURN_TTL_SECS + 1))
                }},
            )
            .await
            .unwrap();
        assert!(!channel_answering(&state, &row).await.unwrap());
        conversations.delete_one(doc! {"_id":&id}).await.unwrap();
    }
    let mut personal = row.clone();
    personal.org_specialist = None;
    let id = Uuid::new_v4().to_string();
    conversations
        .insert_one(doc! {"_id":&id,"user_id":&member_id,
            "active_turn":{"started_at":bson::DateTime::now()},
            "channel":{"nyxbot_channel_id":&row.id}
        })
        .await
        .unwrap();
    assert!(!channel_answering(&state, &personal).await.unwrap());
    conversations
        .update_one(doc! {"_id":&id}, doc! {"$set":{"user_id":OWNER}})
        .await
        .unwrap();
    assert!(channel_answering(&state, &personal).await.unwrap());
    server.abort();
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_channel_human_connect_and_disconnect_keep_same_org_transport_authority() {
    use tower::ServiceExt;
    let (state, _, server) = setup("org_channel_human_lifecycle").await;
    let (_, _, agent, org_id) = org_channel(&state, false).await;
    flags::set_platform_override(
        &state.db,
        flags::NYXAGENT_ENGINE_FLAG_KEY,
        &flags::FlagTarget::Global,
        true,
        OWNER,
    )
    .await
    .unwrap();
    let mut bot = bot_doc("lark", "Organization support");
    bot.insert("user_id", &org_id);
    let bot_id = bot.get_str("_id").unwrap().to_owned();
    state
        .db
        .collection::<bson::Document>("channel_bots")
        .insert_one(bot)
        .await
        .unwrap();
    let personal_bot = bot_doc("lark", "Personal bot");
    let personal_id = personal_bot.get_str("_id").unwrap().to_owned();
    state
        .db
        .collection::<bson::Document>("channel_bots")
        .insert_one(personal_bot)
        .await
        .unwrap();
    let token = crate::crypto::jwt::generate_access_token(
        &state.jwt_keys,
        &state.config,
        &Uuid::parse_str(OWNER).unwrap(),
        "openid",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let app = Router::new()
        .route("/api/v1/assistant/nyxagent/channels", post(connect_channel))
        .route(
            "/api/v1/assistant/nyxagent/channels/{id}",
            axum::routing::delete(disconnect_channel),
        )
        .with_state(state.clone());
    let request = |method: &str, path: &str, body: Value| {
        axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let path = "/api/v1/assistant/nyxagent/channels";
    let refused = Box::pin(app.clone().oneshot(request(
        "POST",
        path,
        json!({"bot_id":personal_id,"agent_id":agent.id}),
    )))
    .await
    .unwrap();
    assert!(
        !refused.status().is_success(),
        "A personal bot cannot expose an org specialist"
    );
    assert!(
        active_for_bot(&state, OWNER, &personal_id)
            .await
            .unwrap()
            .is_none()
    );
    let created = Box::pin(app.clone().oneshot(request(
        "POST",
        path,
        json!({"bot_id":bot_id,"agent_id":agent.id}),
    )))
    .await
    .unwrap();
    let status = created.status();
    let body = body_text(created).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["channel_agent"]["org_specialist"]["org_id"], org_id);
    assert_eq!(
        body["channel_agent"]["org_specialist"]["guest_enabled"],
        true
    );
    let row = active_for_bot(&state, OWNER, &bot_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.user_id, OWNER);
    assert_eq!(row.bot_owner_id.as_deref(), Some(org_id.as_str()));
    assert!(row.owner_sender_ids.is_empty());
    assert_eq!(
        key_service::get_api_key(&state.db, &org_id, &row.route_api_key_id)
            .await
            .unwrap()
            .user_id,
        org_id
    );
    let disconnected = Box::pin(app.oneshot(request(
        "DELETE",
        &format!("{path}/{}", row.id),
        Value::Null,
    )))
    .await
    .unwrap();
    let status = disconnected.status();
    let body = body_text(disconnected).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        active_for_bot(&state, OWNER, &bot_id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        state
            .db
            .collection::<bson::Document>("api_keys")
            .count_documents(doc! {"_id":&row.route_api_key_id,"is_active":true})
            .await
            .unwrap(),
        0
    );
    server.abort();
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_specialist_provider_uses_confirmed_member_thread_dedup_and_live_authority() {
    let (state, calls, server) = setup("org_specialist_provider").await;
    let (row, key, agent, org_id) = org_channel(&state, false).await;
    assert_eq!(
        put_binding(
            State(state.clone()),
            Path("bnd_turns".into()),
            bearer(&key),
            Json(binding_body(&key, OWNER))
        )
        .await
        .status(),
        StatusCode::OK
    );
    ensure_org_partition(&state, &key).await;
    let denied = body_text(
        respond(
            &state,
            &key,
            &event("hello", "7", "org-unverified"),
            "org-unverified",
        )
        .await,
    )
    .await;
    assert!(
        denied.contains("Verify your organization membership"),
        "{denied}"
    );
    assert!(calls.lock().await.is_empty());
    let challenge = org::links::issue(&state.db, OWNER, &row).await.unwrap();
    let observed = body_text(
        respond(
            &state,
            &key,
            &event(challenge["code"].as_str().unwrap(), "7", "org-code"),
            "org-code",
        )
        .await,
    )
    .await;
    assert!(observed.contains("Return to NyxID"), "{observed}");
    assert!(calls.lock().await.is_empty());
    org::links::confirm(&state.db, OWNER, &row, challenge["id"].as_str().unwrap())
        .await
        .unwrap();
    // The same guest-enabled binding must distinguish a denied verified member from a guest.
    let mut guest_enabled = row.clone();
    guest_enabled
        .org_specialist
        .as_mut()
        .unwrap()
        .guests
        .enabled = true;
    let agents = state.db.collection::<bson::Document>("assistant_agents");
    agents
        .update_one(
            doc! {"_id": &agent.id},
            doc! {"$set": {"org_user_ids": [], "org_use_revision": 1_i64}},
        )
        .await
        .unwrap();
    assert!(
        org::sender(&state.db, &guest_enabled, "7", true, &agent.id)
            .await
            .is_err()
    );
    let (guest, _) = org::sender(
        &state.db,
        &guest_enabled,
        "unverified-sender",
        true,
        &agent.id,
    )
    .await
    .unwrap();
    assert!(guest.guest && guest.actor_id == org_id);
    agents
        .update_one(
            doc! {"_id": &agent.id},
            doc! {"$set": {"org_user_ids": [OWNER]}},
        )
        .await
        .unwrap();
    crate::services::security_readiness_service::ready_test_replica(&state.db).await;
    guest_runtime_tests::enable_guest_test_bot(&state, &row.channel_bot_id).await;
    state
        .db
        .collection::<bson::Document>("channel_guest_activation")
        .delete_one(doc! {"_id": crate::services::channel_guest_access::FLAG})
        .await
        .unwrap();
    assert!(matches!(
        crate::services::channel_guest_access::select_mode(&state.db, &row.channel_bot_id).await,
        Err(AppError::SecurityReadinessUnavailable)
    ));
    let body = event("Summarize today's request", "7", "org-first");
    let answer = body_text(respond(&state, &key, &body, "org-first").await).await;
    assert!(answer.contains("Here is your answer"), "{answer}");
    assert_eq!(calls.lock().await.len(), 1);
    let stored:AssistantConversation=state.db.collection(CONVERSATIONS).find_one(doc!{"user_id":OWNER,"agent_id":&agent.id,"reply_channel.org_execution":{"$type":"object"}}).await.unwrap().unwrap();
    assert_eq!(stored.agent_owner_id.as_deref(), Some(org_id.as_str()));
    assert!(!stored.guest_turn && stored.channel.is_none());
    assert!(
        stored
            .reply_channel
            .as_ref()
            .unwrap()
            .org_execution
            .as_ref()
            .is_some_and(|e| e.actor_id == OWNER && !e.guest)
    );
    let retry = respond(&state, &key, &body, "org-first").await;
    let _ = body_text(retry).await;
    assert_eq!(
        calls.lock().await.len(),
        1,
        "provider retry must not start another turn"
    );
    state
        .db
        .collection::<bson::Document>("org_memberships")
        .update_one(
            doc! {"org_user_id":&org_id,"member_user_id":OWNER},
            doc! {"$set":{"role":"member"}},
        )
        .await
        .unwrap();
    let refused = respond(
        &state,
        &key,
        &event("again", "7", "org-demoted"),
        "org-demoted",
    )
    .await;
    assert!(!refused.status().is_success());
    assert_eq!(calls.lock().await.len(), 1);
    server.abort();
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_channel_chat_override_requires_maintenance_on_both_specialists() {
    let (state, _, server) = setup("org_channel_override_maintenance").await;
    let (row, _, agent, _) = org_channel(&state, false).await;
    let db = &state.db;
    let mut other = agent.clone();
    other.id = Uuid::new_v4().to_string();
    other.name = "chat-override".into();
    other.org_maintainer_user_ids = Some(Vec::new());
    use crate::models::assistant_agent::{AssistantAgent, COLLECTION_NAME as AGENTS};
    let agents = db.collection::<AssistantAgent>(AGENTS);
    agents.insert_one(&other).await.unwrap();
    let chat = chats::record_chat(
        &state,
        &row,
        &chats::group_partition("test-group", None),
        &chats::ChatFacts {
            kind: "group",
            chat_id: "test-group".into(),
            thread_id: None,
            owner: false,
            title: None,
        },
        None,
    )
    .await
    .unwrap();
    let update = chats::ChatSettings {
        agent_id: Some(other.id.clone()),
        ..Default::default()
    };
    assert!(
        chats::update_chat(&state, OWNER, &chat.id, &update)
            .await
            .is_err()
    );
    agents
        .update_one(
            doc! {"_id":&other.id},
            doc! {"$set":{"org_maintainer_user_ids":[OWNER]}},
        )
        .await
        .unwrap();
    chats::update_chat(&state, OWNER, &chat.id, &update)
        .await
        .unwrap();
    agents
        .update_one(
            doc! {"_id":&other.id},
            doc! {"$set":{"org_maintainer_user_ids":[]},"$inc":{"org_maintain_revision":1_i64}},
        )
        .await
        .unwrap();
    let restore = chats::ChatSettings {
        agent_id: Some("default".into()),
        ..Default::default()
    };
    assert!(
        chats::update_chat(&state, OWNER, &chat.id, &restore)
            .await
            .is_err()
    );
    let saved = db
        .collection::<NyxbotThread>(THREADS)
        .find_one(doc! {"_id":&chat.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.agent_id, Some(other.id));
    server.abort();
    db.drop().await.unwrap();
}

pub(super) async fn org_channel(
    state: &AppState,
    native: bool,
) -> (
    NyxbotChannel,
    String,
    crate::models::assistant_agent::AssistantAgent,
    String,
) {
    crate::services::security_readiness_service::ready_test_replica(&state.db).await;
    org::ensure_indexes(&state.db).await.unwrap();
    state
        .db
        .collection::<bson::Document>("audit_log")
        .create_index(
            mongodb::IndexModel::builder()
                .keys(doc! {"event_type":1,"created_at":-1})
                .build(),
        )
        .await
        .unwrap();
    for flag in [org::FLAG, "assistant:org-agents"] {
        flags::set_platform_override(&state.db, flag, &flags::FlagTarget::Global, true, OWNER)
            .await
            .unwrap();
    }
    let org_id = Uuid::new_v4().to_string();
    state
        .db
        .collection(USERS)
        .insert_one(test_user(&org_id, UserType::Org))
        .await
        .unwrap();
    state
        .db
        .collection("org_memberships")
        .insert_one(crate::test_utils::test_membership(
            &org_id,
            OWNER,
            crate::models::org_membership::OrgRole::Admin,
            None,
        ))
        .await
        .unwrap();
    let (agent, _) = team::create_specialist_for(
        &state.db,
        &state.encryption_keys,
        OWNER,
        &org_id,
        team::CreateRequest {
            name: "org-channel-specialist".into(),
            description: "Organization support".into(),
            display_name: None,
            persona: None,
            voice_instructions: None,
            targets: Default::default(),
            account_read: false,
            machines: None,
            logins: None,
            specialty: None,
            created_by: "user",
        },
    )
    .await
    .unwrap()
    .unwrap();
    let (mut row, key) = if native {
        native_tests::native_channel(state).await
    } else {
        channel(state, "gateway").await
    };
    row.bot_owner_id = Some(org_id.clone());
    let secrets: &[(BotSecret, &[u8])] = if native {
        &[(BotSecret::Token, b"test-discord-token")]
    } else {
        &[]
    };
    set_bot_secrets(state, &row, doc! {"user_id":&org_id}, secrets).await;
    let bot = channel_bot_service::get_bot(&state.db, &row.channel_bot_id)
        .await
        .unwrap();
    let mut binding = org::link_target(&state.db, OWNER, &bot, &agent)
        .await
        .unwrap()
        .unwrap();
    // These protocol fixtures model an existing binding before the new default.
    binding.guests.enabled = false;
    binding.guests.revision.clear();
    state
        .db
        .collection::<bson::Document>("api_keys")
        .update_one(
            doc! {"_id":&row.route_api_key_id},
            doc! {"$set":{"user_id":&org_id}},
        )
        .await
        .unwrap();
    state
        .db
        .collection::<bson::Document>("channel_conversations")
        .update_one(
            doc! {"_id":&row.route_id},
            doc! {"$set":{"user_id":&org_id}},
        )
        .await
        .unwrap();
    state.db.collection::<bson::Document>(CHANNELS).update_one(doc!{"_id":&row.id},doc!{"$set":{"bot_owner_id":&org_id,"agent_id":&agent.id,"org_specialist":bson::to_bson(&binding).unwrap()}}).await.unwrap();
    row.agent_id = Some(agent.id.clone());
    row.org_specialist = Some(binding);
    (row, key, agent, org_id)
}

async fn ensure_org_partition(state: &AppState, key: &str) {
    let response = put_conversation(
        State(state.clone()),
        Path(("bnd_turns".into(), PARTITION.into())),
        bearer(key),
    )
    .await;
    let status = response.status();
    assert_eq!(status, StatusCode::OK, "{}", body_text(response).await);
}

#[tokio::test]
async fn org_channel_cold_guest_model_setup_and_real_platform_model_bill_only_the_org() {
    Box::pin(cold_guest_model_setup(false, false, false)).await;
}

#[tokio::test]
async fn native_discord_notification_releases_org_guest_for_next_paid_answer() {
    Box::pin(cold_guest_model_setup(true, false, false)).await;
}

#[tokio::test]
async fn nyxbot_guest_runtime_organization_specialist_uses_cold_setup_and_org_billing() {
    Box::pin(cold_guest_model_setup(false, true, false)).await;
}

async fn cold_guest_model_setup(native: bool, addon: bool, followed: bool) {
    use tower::ServiceExt;
    let db_name = if followed {
        "org_guest_discord_enrolled_follow"
    } else if addon {
        "org_channel_cold_model_addon"
    } else if native {
        "org_guest_discord_deleted"
    } else {
        "org_channel_cold_model"
    };
    let (mut state, _, old) = setup(db_name).await;
    old.abort();
    let (row, key, agent, org_id) = org_channel(&state, native).await;
    crate::test_utils::set_test_approval_preference(&state.db, &org_id, false).await;
    crate::billing_integration_tests::create_usage_index(&state.db).await;
    state.billing = Arc::new(crate::billing_integration_tests::billing_service(
        &state.db,
        Arc::new(crate::billing_integration_tests::FakeLago::default()),
        1000,
    ));
    for metric in ["platform_tokens", "platform_requests", "platform_bytes"] {
        let mut rate = crate::billing_integration_tests::rate(metric, Utc::now());
        // A realistic model price leaves room for setup plus the first answer
        // within the intentionally small one-credit binding budget.
        rate.credits_per_unit_micros = 1;
        state
            .db
            .collection("billing_rate_cache")
            .insert_one(rate)
            .await
            .unwrap();
    }
    let provider = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST")).respond_with(wiremock::ResponseTemplate::new(200)
        .set_body_json(json!({"id":"model-answer","model":"fixture-model","output":[],"usage":{"input_tokens":7,"output_tokens":3,"total_tokens":10}}))).mount(&provider).await;
    let catalog = state
        .db
        .collection::<DownstreamService>(SERVICES)
        .find_one(doc! {"slug":"fixture-model"})
        .await
        .unwrap()
        .unwrap();
    state
        .db
        .collection::<bson::Document>(SERVICES)
        .update_one(
            doc! {"_id":&catalog.id},
            doc! {"$set":{
            "base_url":provider.uri(),"platform_key":{"enabled":true,"audience":"public"},
            "billing":{"platform_billable":true,"platform_charge_nyxid_credentials_only":false}}},
        )
        .await
        .unwrap();
    let connection = crate::services::assistant_authority_tests::connected(
        &state.db,
        &org_id,
        "fixture-model",
        &provider.uri(),
    )
    .await;
    state.db.collection::<bson::Document>("user_services").update_one(doc!{"_id":&connection},doc!{"$set":{
        "catalog_service_id":&catalog.id,"credential_binding":"platform","auth_method":"bearer","source":"manual"}}).await.unwrap();
    state
        .db
        .collection::<bson::Document>(CHANNELS)
        .update_one(
            doc! {"_id":&row.id},
            doc! {"$set":{"private_chats":"everyone"}},
        )
        .await
        .unwrap();
    let callbacks = Router::new()
        .route(
            "/api/v1/proxy/s/{slug}/{*path}",
            axum::routing::any(guest_model_tests::model_callback),
        )
        .layer(axum::Extension(
            crate::handlers::assistant_nyxagent::SERVER_TURN_POLICY,
        ))
        .with_state(state.clone());
    let observations: Calls = Default::default();
    let sink = observations.clone();
    let expected_response_id = followed.then(|| {
        dispatch_identity::native_response(
            &row.id,
            row.binding_id.as_deref().unwrap(),
            "org-cold-first",
        )
    });
    let (callback_deadline_tx, callback_deadline_rx) =
        tokio::sync::watch::channel(None::<tokio::time::Instant>);
    let followed_trace = expected_response_id.as_ref().map(|id| {
        enrolled_follow::FollowedTrace::new(
            dispatch_identity::native_event(id),
            callback_deadline_rx.clone(),
        )
    });
    let model_trace = followed_trace.clone();
    let db = state.db.clone();
    let setup_state = state.clone();
    let (_, mcp_router) = crate::routes::build_router_with_state(state.clone());
    let mcp_router = mcp_router.with_state(state.clone());
    let model_endpoint = post(
        move |headers: HeaderMap,
              arrival: Option<axum::Extension<enrolled_follow::ModelArrival>>,
              Json(body): Json<Value>| {
            let callbacks = callbacks.clone();
            let sink = sink.clone();
            let db = db.clone();
            let mcp_router = mcp_router.clone();
            let setup_state = setup_state.clone();
            let model_trace = model_trace.clone();
            let setup_call =
                body["input"] == crate::services::assistant_guest_model_setup::INSTRUCTION;
            let entry = model_trace.as_ref().map(|trace| {
                trace.classify(
                    &arrival
                        .as_ref()
                        .expect("raw model arrival precedes JSON extraction")
                        .0,
                    setup_call,
                )
            });
            async move {
                let recorded_trace = model_trace.clone();
                let callback = move |deadline: Option<tokio::time::Instant>| {
                    Box::pin(async move {
                        let bearer = headers["authorization"].clone();
                        let (_, key, _) = key_service::validate_api_key(
                            &db,
                            bearer.to_str().unwrap().strip_prefix("Bearer ").unwrap(),
                        )
                        .await
                        .unwrap();
                        let conversation = db
                            .collection::<AssistantConversation>(CONVERSATIONS)
                            .find_one(doc! {"credential_api_key_id":&key.id})
                            .await
                            .unwrap()
                            .unwrap();
                        if let Some(trace) = recorded_trace.as_ref() {
                            trace.authenticate(entry.unwrap(), &conversation);
                        }
                        if followed && conversation.guest_model_setup {
                            Box::pin(enrolled_follow::pending_authority(
                                &setup_state,
                                &conversation,
                            ))
                            .await;
                        }
                        let discovery = if followed && conversation.guest_turn {
                            enrolled_follow::live_discovery(
                                mcp_router,
                                &setup_state,
                                &conversation,
                                bearer.clone(),
                            )
                            .await
                        } else {
                            Value::Null
                        };
                        let response=callbacks.oneshot(axum::http::Request::builder().method("POST").uri("/api/v1/proxy/s/fixture-model/responses")
                .header("authorization",bearer).header("content-type","application/json").header("accept","*/*")
                .body(Body::from(json!({"model":"fixture-model","store":false,"input":body["input"],"stream":false}).to_string())).unwrap()).await.unwrap();
                        let status = response.status();
                        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                            .await
                            .unwrap();
                        let observation = json!({"actor":conversation.user_id,"setup":conversation.guest_model_setup,"guest":conversation.guest_turn,"status":status.as_u16(),"body":String::from_utf8_lossy(&bytes),
                 "discovery":discovery,"conversation_id":conversation.id,"api_key_id":key.id,"turn_id":conversation.active_turn.as_ref().unwrap().turn_id,"contexts":turn_context_tests::contexts(&body),"input":body["input"],
                "instructions":body["instructions"], "persisted_context":conversation.active_turn.as_ref().unwrap().channel_context});
                        if let Some(trace) = recorded_trace.as_ref() {
                            if !trace.record(deadline.unwrap(), &sink, observation).await {
                                return enrolled_follow::FollowedTrace::failure(
                                    "fixture_late_model_observation",
                                );
                            }
                        } else {
                            sink.lock().await.push(observation);
                        }
                        let session = format!("conv_{}", Uuid::new_v4().simple());
                        let event = json!({"type":"response.completed","sequence_number":0,"response":{"id":format!("resp_{}_{}",&session[5..],Uuid::new_v4().simple()),
                "conversation":{"id":session},"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Organization answer"}]}]}});
                        axum::response::Sse::new(futures::stream::iter([Ok::<_, Infallible>(
                            Event::default().data(event.to_string()),
                        )]))
                        .into_response()
                    })
                };
                if let Some(trace) = model_trace {
                    // Both callbacks share the funded deadline. Hidden setup
                    // still finishes after disconnect, with a bounded lifetime.
                    let run = trace.run(entry.unwrap(), move |deadline| callback(Some(deadline)));
                    if setup_call {
                        tokio::spawn(run).await.unwrap()
                    } else {
                        run.await
                    }
                } else {
                    tokio::spawn(callback(None)).await.unwrap()
                }
            }
        },
    );
    let upstream = Router::new().route_service(
        "/v1/responses",
        enrolled_follow::ArrivalService::new(model_endpoint, followed_trace.clone()),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, upstream).await.unwrap();
    });
    state
        .db
        .collection::<bson::Document>(SERVICES)
        .update_one(
            doc! {"slug":engine::SERVICE_SLUG},
            doc! {"$set":{"base_url":format!("http://{address}")}},
        )
        .await
        .unwrap();
    if !native {
        assert_eq!(
            put_binding(
                State(state.clone()),
                Path("bnd_turns".into()),
                bearer(&key),
                Json(binding_body(&key, OWNER))
            )
            .await
            .status(),
            StatusCode::OK
        );
        ensure_org_partition(&state, &key).await;
    }
    // A historical untouched binding is enabled without requiring a wallet.
    state.db.collection::<bson::Document>(CHANNELS).update_one(doc! {"_id":&row.id},
        doc! {"$set":{"org_specialist.guests.enabled":false,"org_specialist.guests.revision":""}}).await.unwrap();
    org::defaults::sweep(&state.db).await.unwrap();
    let migrated = org::management::load(&state.db, OWNER, &row.id, true)
        .await
        .unwrap();
    assert!(migrated.org_specialist.as_ref().unwrap().guests.enabled);
    let settings = org::management::view(&state.db, OWNER, &migrated)
        .await
        .unwrap();
    assert_eq!(settings["health"]["action"], "enable_billing");
    let discord = if followed {
        Some(wiremock::MockServer::start().await)
    } else {
        None
    };
    let _discord_guard =
        followed.then(|| native_tests::NativeDiscordFixtureGuard(row.channel_bot_id.clone()));
    if let Some(discord) = &discord {
        native_tests::enable_thread_follow(&state).await;
        crate::services::nyxbot_gateway_source::TEST_DISCORD_BASES
            .lock()
            .unwrap()
            .insert(row.channel_bot_id.clone(), discord.uri());
        thread_follow::TEST_ADAPTERS.lock().unwrap().insert(
            row.channel_bot_id.clone(),
            Arc::new(
                crate::services::channel_adapters::discord::DiscordAdapter::media_test_adapter(
                    &discord.uri(),
                ),
            ),
        );
        wiremock::Mock::given(wiremock::matchers::path("/channels/201"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({"id":"201","type":11,"parent_id":"200","guild_id":"300","thread_metadata":{"archived":false,"locked":false}}))).mount(discord).await;
        wiremock::Mock::given(wiremock::matchers::path("/channels/201/messages"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(discord)
            .await;
        wiremock::Mock::given(wiremock::matchers::path_regex("^/channels/201/messages/[0-9]+$"))
            .respond_with(|r:&wiremock::Request| {
                let id=r.url.path().rsplit('/').next().unwrap();
                wiremock::ResponseTemplate::new(200).set_body_json(json!({"id":id,"channel_id":"201","type":0,
                    "author":{"id":"8","bot":false},"content":if id=="501" {"Hello without billing"} else {"Hello, first visitor"},
                    "mentions":[{"id":"100"}],"mention_roles":[],"mention_everyone":false,"attachments":[]}))
            }).mount(discord).await;
        let parent = chats::record_chat(
            &state,
            &row,
            &chats::group_partition("200", None),
            &chats::ChatFacts {
                kind: "group",
                chat_id: "200".into(),
                thread_id: None,
                owner: false,
                title: None,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            state
                .db
                .collection::<bson::Document>(THREADS)
                .update_one(
                    doc! {"_id":&parent.id},
                    doc! {"$set":{"members":"everyone","reply_mode":"mention","threads":"follow"}}
                )
                .await
                .unwrap()
                .matched_count,
            1
        );
    }
    let message = |id: &str, text: &str| {
        if native {
            let mut request = native_tests::native_event(&row, id, text);
            request["event_context"]["activity"]["actor"]["id"] = json!("8");
            request["metadata"]["cmaeg.actor"] = json!("8");
            if followed {
                request["event_context"]["activity"]["conversation"] =
                    json!({"kind":"group","id":"201","thread_id":"201"});
                request["event_context"]["activity"]["kind"]["mentions_bot"] = json!(true);
            }
            request
        } else {
            event(text, "7", id)
        }
    };
    let unavailable = message("501", "Hello without billing");
    let reply = body_text(respond(&state, &key, &unavailable, "org-default-no-wallet").await).await;
    // Followed ingress maps an execution failure, including absent billing, to
    // its existing typed StartFailure notice before native SSE serialization.
    let expected = if followed {
        Notice::StartFailure.text(Default::default())
    } else {
        org::UNAVAILABLE
    };
    assert!(
        reply.contains(expected),
        "{reply}; model={}",
        followed_trace
            .as_ref()
            .map(|trace| trace.diagnostic(&observations))
            .unwrap_or(Value::Null)
    );
    if let Some(trace) = &followed_trace {
        trace.assert_no_entries(&observations, &reply);
        assert!(
            observations.try_lock().is_ok_and(|calls| calls.is_empty()),
            "{reply}; {}",
            trace.diagnostic(&observations)
        );
    } else {
        assert!(observations.lock().await.is_empty());
    }
    assert!(provider.received_requests().await.unwrap().is_empty());
    for collection in [
        crate::models::org_channel::HOLDS,
        crate::models::usage_meter::COLLECTION_NAME,
    ] {
        assert_eq!(
            state
                .db
                .collection::<bson::Document>(collection)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }
    if let Some(trace) = &followed_trace {
        assert!(
            trace.begin_funding(),
            "{reply}; {}",
            trace.diagnostic(&observations)
        );
    }
    state.billing.ensure_wallet(&org_id).await.unwrap();
    if native && !followed {
        let delete = native_tests::deletion(&row, "501", "8");
        let accepted = respond(&state, &key, &delete, "guest-delete").await;
        assert_eq!(accepted.status(), StatusCode::OK);
        let id = accepted.headers()["x-cma-response-id"]
            .to_str()
            .unwrap()
            .to_owned();
        drop(accepted); // CMA releases the POST observer and resumes by response ID.
        let response =
            native_responses::snapshot(State(state.clone()), Path(id), bearer(&key)).await;
        let snapshot: Value = serde_json::from_str(&body_text(response).await).unwrap();
        assert_eq!(snapshot["status"], "completed");
        assert_eq!(snapshot["output"], json!([]));
        assert!(observations.lock().await.is_empty());
    }
    if addon {
        guest_runtime_tests::enable_guest_test_bot(&state, &row.channel_bot_id).await;
    }
    if let Some(trace) = &followed_trace {
        assert!(
            trace.funded(),
            "{reply}; {}",
            trace.diagnostic(&observations)
        );
    }
    let body = message("502", "Hello, first visitor");
    let response = respond(&state, &key, &body, "org-cold-first").await;
    // The original native budget starts with SSE consumption. It covers the
    // active callback's entire mounted probe, observation lock and native drain.
    let deadline =
        followed.then(|| tokio::time::Instant::now() + std::time::Duration::from_secs(55));
    let _ = callback_deadline_tx.send_replace(deadline);
    let actual_response_id = response
        .headers()
        .get("x-cma-response-id")
        .and_then(|id| id.to_str().ok())
        .map(str::to_owned);
    let native_header_valid = expected_response_id.as_deref().is_none_or(|expected| {
        response.status() == StatusCode::OK && actual_response_id.as_deref() == Some(expected)
    });
    let response = if let Some(deadline) = deadline {
        match tokio::time::timeout_at(deadline, body_text(response)).await {
            Ok(response) => response,
            Err(_) => {
                "native response and its callback probe exhausted the existing 55-second budget"
                    .into()
            }
        }
    } else {
        body_text(response).await
    };
    let native_completed = expected_response_id
        .as_deref()
        .is_none_or(|expected| enrolled_follow::completed_native_response(&response, expected));
    let diagnostic = followed_trace
        .as_ref()
        .map(|trace| trace.diagnostic(&observations))
        .unwrap_or(Value::Null);
    assert!(
        response.contains("Organization answer"),
        "{response}; no_wallet={reply}; response_id={actual_response_id:?}; expected={expected_response_id:?}; model={diagnostic}"
    );
    assert!(
        native_header_valid && native_completed,
        "native response must identify event 502 and complete without an error frame: {response}; no_wallet={reply}; response_id={actual_response_id:?}; expected={expected_response_id:?}; model={diagnostic}"
    );
    let checks = Box::pin(async {
        let inventory = async {
            loop {
                let seen = observations.lock().await.clone();
                if seen.len() >= 2 && followed_trace.as_ref().is_none_or(|trace| trace.finished()) {
                    break seen;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        let mut seen = if followed {
            inventory.await
        } else {
            tokio::time::timeout(std::time::Duration::from_secs(10), inventory)
                .await
                .expect("setup and guest model callbacks must finish")
        };
        seen.sort_by_key(|call| call["setup"].as_bool() != Some(true));
        assert_eq!(
            seen.len(),
            2,
            "one hidden setup and one guest model call: {seen:?}"
        );
        assert_eq!(seen[0]["setup"], true);
        assert_eq!(seen[1]["guest"], true);
        assert_eq!(
            !seen[1]["persisted_context"]["channel_guest"].is_null(),
            addon
        );

        assert_eq!(
            seen[1]["instructions"]
                .to_string()
                .contains("send a direct message to this bot"),
            addon,
        );
        assert!(seen[0]["contexts"].as_array().unwrap().is_empty());
        let contexts = seen[1]["contexts"].as_array().unwrap();
        assert_eq!(contexts.len(), 1);
        assert_eq!(contexts[0]["identity"]["platform"], row.platform);
        assert_eq!(
            contexts[0]["identity"]["channel_bot_id"],
            row.channel_bot_id
        );
        assert_eq!(contexts[0]["sender"]["classification"], "org_guest");
        assert_eq!(
            contexts[0]["conversation"]["kind"],
            if followed { "group" } else { "private" }
        );
        assert_eq!(
            seen[1]["persisted_context"]["channel_bot_id"],
            row.channel_bot_id
        );
        let input = seen[1]["input"].as_str().unwrap();
        assert!(input.contains("The linking administrator supplies transport only"));
        assert!(input.contains("Guest model and tool use is charged to the organization"));
        assert!(input.contains("including writes that meet the tool's stated conditions"));
        assert!(input.contains(
            "Guest execution cannot use account tools, machines, saved logins or approvals"
        ));
        assert!(!input.contains("NyxID verified this sender as the owner."));
        for call in &seen {
            assert_eq!(call["actor"], org_id);
            assert_eq!(call["status"], 200, "{call:?}");
        }
        assert_eq!(
            state
                .db
                .collection::<bson::Document>("assistant_acknowledgements")
                .count_documents(doc! {"user_id":&org_id})
                .await
                .unwrap(),
            0,
            "delegated model setup must not ask a public guest for an approval"
        );
        let stored = state
            .db
            .collection::<crate::models::assistant_agent::AssistantAgent>("assistant_agents")
            .find_one(doc! {"_id":&agent.id})
            .await
            .unwrap()
            .unwrap();
        assert!(stored.owner_model_route.is_some());
        let rows: Vec<crate::models::usage_meter::UsageMeterRow> = state
            .db
            .collection("usage_meter")
            .find(doc! {"service_slug":"fixture-model"})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        for usage in rows {
            assert_eq!(usage.billing_owner_id, org_id);
            assert!(usage.org_channel_guest.is_some());
            assert_eq!(
                usage.credential_class,
                crate::models::usage_meter::CredentialClass::NyxidManagedMaster
            );
        }
        assert_eq!(
            state
                .db
                .collection::<bson::Document>("billing_wallet")
                .count_documents(doc! {"owner_id":OWNER})
                .await
                .unwrap(),
            0,
            "transport principal must not become a payer"
        );
        if followed {
            Box::pin(enrolled_follow::assertions(&state, &row, &org_id, &seen[1])).await;
        }
        if let Some(trace) = &followed_trace {
            trace.close_success(&observations);
        }
    });
    if let Some(deadline) = deadline {
        assert!(
            tokio::time::Instant::now() < deadline,
            "funded observations exhausted the shared deadline: {response}; no_wallet={reply}; {}",
            followed_trace.as_ref().unwrap().diagnostic(&observations)
        );
        let completed = tokio::time::timeout_at(deadline, checks).await;
        assert!(
            completed.is_ok() && tokio::time::Instant::now() < deadline,
            "funded observations exhausted the shared deadline: {response}; no_wallet={reply}; {}",
            followed_trace.as_ref().unwrap().diagnostic(&observations)
        );
    } else {
        checks.await;
    }
    server.abort();
    state.db.drop().await.unwrap();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuestGroupCase {
    Followed,
    Unfollowed,
    FailedSetup,
    RouteDrift,
    SlowAdmission,
}

async fn org_guest_group_dm_group(case: GuestGroupCase) {
    use crate::models::channel_message::ChannelMessage;
    use crate::models::channel_thread::{
        ChannelThreadFacts, ThreadAddress, ThreadKind, ThreadSenderKind,
    };
    use crate::services::channel_platform::InboundMessage;
    use crate::services::channel_thread_follow_service as follow;
    use futures::TryStreamExt;
    use tower::ServiceExt;

    let followed = case != GuestGroupCase::Unfollowed;
    let failed_record = case == GuestGroupCase::FailedSetup;
    let route_retry = case == GuestGroupCase::RouteDrift;
    let (mut state, _, old) = setup(&format!("org_guest_surface_{case:?}")).await;
    old.abort();
    let (mut row, key, agent, org_id) = org_channel(&state, false).await;
    crate::test_utils::set_test_approval_preference(&state.db, &org_id, false).await;
    crate::billing_integration_tests::create_usage_index(&state.db).await;
    state.billing = Arc::new(crate::billing_integration_tests::billing_service(
        &state.db,
        Arc::new(crate::billing_integration_tests::FakeLago::default()),
        1000,
    ));
    state.billing.ensure_wallet(&org_id).await.unwrap();
    for metric in ["platform_tokens", "platform_requests", "platform_bytes"] {
        let mut rate = crate::billing_integration_tests::rate(metric, Utc::now());
        rate.credits_per_unit_micros = 1;
        state
            .db
            .collection("billing_rate_cache")
            .insert_one(rate)
            .await
            .unwrap();
    }
    let provider = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
            "id":"trace-model-answer","model":"fixture-model","output":[],
            "usage":{"input_tokens":7,"output_tokens":3,"total_tokens":10}
        })))
        .mount(&provider)
        .await;
    let catalog = state
        .db
        .collection::<DownstreamService>(SERVICES)
        .find_one(doc! {"slug":"fixture-model"})
        .await
        .unwrap()
        .unwrap();
    state
        .db
        .collection::<bson::Document>(SERVICES)
        .update_one(
            doc! {"_id":&catalog.id},
            doc! {"$set":{
                "base_url":provider.uri(),"platform_key":{"enabled":true,"audience":"public"},
                "billing":{"platform_billable":true,"platform_charge_nyxid_credentials_only":false}
            }},
        )
        .await
        .unwrap();
    let connection = crate::services::assistant_authority_tests::connected(
        &state.db,
        &org_id,
        "fixture-model",
        &provider.uri(),
    )
    .await;
    state
        .db
        .collection::<bson::Document>("user_services")
        .update_one(
            doc! {"_id":&connection},
            doc! {"$set":{
                "catalog_service_id":&catalog.id,"credential_binding":"platform",
                "auth_method":"bearer","source":"manual"
            }},
        )
        .await
        .unwrap();
    org::management::update(
        &state.db,
        OWNER,
        &row,
        org::management::GuestSettings {
            expected_revision: None,
            enabled: true,
            service_ids: Some(vec![]),
            daily_credits: Some(crate::models::credits::Credits::from_whole(1)),
        },
        None,
    )
    .await
    .unwrap();

    row = load_channel(&state, OWNER, &row.id).await.unwrap();
    assert!(row.org_specialist.as_ref().unwrap().guests.enabled);
    state
        .db
        .collection::<bson::Document>("api_keys")
        .update_one(
            doc! {"_id": &row.route_api_key_id},
            doc! {"$set": {"callback_url": "https://example.test/callback"}},
        )
        .await
        .unwrap();
    row.platform = "lark".into();
    row.gateway_channel_id = Some("cmaeg1.ch.test".into());
    row.gateway_bot_id = Some("ou_bot".into());
    row.gateway_version = Some(1);
    row.gateway_bot_mentions.supported = true;
    row.gateway_bot_mentions.enabled = true;
    row.gateway_bot_mentions.checked_at = Some(Utc::now());
    row.gateway_threads.supported = true;
    row.gateway_threads.version = Some(1);
    row.gateway_threads.enabled = true;
    row.gateway_threads.checked_at = Some(Utc::now());
    state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .replace_one(doc! {"_id":&row.id}, &row)
        .await
        .unwrap();
    set_bot_secrets(
        &state,
        &row,
        doc! {"platform":"lark","user_id":&org_id,"platform_bot_id":"ou_bot"},
        &[(BotSecret::Token, b"app:secret")],
    )
    .await;
    state
        .db
        .collection::<bson::Document>("channel_conversations")
        .update_one(
            doc! {"_id":row.route_id.as_deref().unwrap()},
            doc! {"$set":{"platform":"lark","platform_conversation_type":"group","user_id":&org_id}},
        )
        .await
        .unwrap();
    let callbacks = Router::new()
        .route(
            "/api/v1/proxy/s/{slug}/{*path}",
            axum::routing::any(guest_model_tests::model_callback),
        )
        .layer(axum::Extension(
            crate::handlers::assistant_nyxagent::SERVER_TURN_POLICY,
        ))
        .with_state(state.clone());
    let observations: Calls = Default::default();
    let sink = observations.clone();
    let (completed_calls, mut completed) = tokio::sync::watch::channel(0_usize);
    async fn await_callbacks(completed: &mut tokio::sync::watch::Receiver<usize>, expected: usize) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while *completed.borrow_and_update() < expected {
                completed.changed().await.expect("mock callback sender");
            }
        })
        .await
        .expect("model callback settlement and observation must complete");
    }
    let db = state.db.clone();
    let drifted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let capacity_notice = Arc::new(tokio::sync::Notify::new());
    let guest_wait = capacity_notice.clone();
    let upstream=Router::new().route("/v1/responses",post(move |headers:HeaderMap,Json(body):Json<Value>| {
        let guest_wait = guest_wait.clone();
        let callbacks=callbacks.clone();let sink=sink.clone();let db=db.clone();let drifted=drifted.clone();let completed_calls=completed_calls.clone();
        async move {
            let bearer=headers["authorization"].clone();
            let (_,key,_)=key_service::validate_api_key(&db,bearer.to_str().unwrap().strip_prefix("Bearer ").unwrap()).await.unwrap();
            let conversation=db.collection::<AssistantConversation>(CONVERSATIONS).find_one(doc!{"credential_api_key_id":&key.id}).await.unwrap().unwrap();
            if route_retry && conversation.guest_turn && !drifted.swap(true,std::sync::atomic::Ordering::SeqCst) {
                // Drift after runtime readiness but before the real callback: the
                // callback must record route_mismatch and force a fresh setup.
                db.collection::<bson::Document>(crate::services::assistant_service_execution::COLLECTION)
                    .update_many(doc! {"kind":crate::services::assistant_guest_model_setup::KIND,"user_id":&conversation.user_id},
                        doc! {"$set":{"route.execution":"stale-execution"}}).await.unwrap();
                db.collection::<bson::Document>("assistant_agents").update_one(doc! {"_id":&conversation.agent_id},
                    doc! {"$set":{"owner_model_route.execution":"stale-execution"}}).await.unwrap();
            }
            // Setup can be cancelled after model acceptance while this callback
            // is still settling. Record invocation order and await completion below.
            let observation_index = {
                let mut observations = sink.lock().await;
                let index = observations.len();
                observations.push(Value::Null);
                index
            };
            let response=callbacks.oneshot(axum::http::Request::builder().method("POST").uri("/api/v1/proxy/s/fixture-model/responses")
                .header("authorization",bearer).header("content-type","application/json").header("accept","*/*")
                .body(Body::from(json!({"model":"fixture-model","store":false,"input":body["input"],"stream":false}).to_string())).unwrap()).await.unwrap();
            let status=response.status();let bytes=axum::body::to_bytes(response.into_body(),1024*1024).await.unwrap();
            sink.lock().await[observation_index] = json!({"conversation_id":conversation.id,"api_key_id":key.id,"actor":conversation.user_id,"setup":conversation.guest_model_setup,"guest":conversation.guest_turn,"status":status.as_u16(),"body":String::from_utf8_lossy(&bytes),
                "request_key":headers["idempotency-key"].to_str().unwrap(),
                "contexts":turn_context_tests::contexts(&body),"input":body["input"],
                "persisted_context":conversation.active_turn.as_ref().unwrap().channel_context});
            completed_calls.send_modify(|count| *count += 1);
            if case == GuestGroupCase::SlowAdmission && conversation.guest_turn
                && conversation.channel.as_ref().is_some_and(|origin| origin.thread.is_some()) {
                tokio::time::timeout(Duration::from_secs(60), guest_wait.notified())
                    .await.expect("slow guest admission must send a capacity notice");
            }
            let session=format!("conv_{}",Uuid::new_v4().simple());
            let event=json!({"type":if status.is_success(){"response.completed"}else{"response.failed"},"sequence_number":0,"response":{"id":format!("resp_{}_{}",&session[5..],Uuid::new_v4().simple()),
                "conversation":{"id":session},"status":if status.is_success(){"completed"}else{"failed"},"error":if status.is_success(){Value::Null}else{json!({"code":"model_error","message":"Model callback refused"})},"output":if status.is_success(){json!([{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Organization answer"}]}])}else{json!([])}}});
            let setup = conversation.guest_model_setup;
            axum::response::Sse::new(futures::stream::once(async move {
                if setup {futures::future::pending::<()>().await;}
                Ok::<_,Infallible>(Event::default().data(event.to_string()))
            })).into_response()
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, upstream).await.unwrap();
    });
    state
        .db
        .collection::<bson::Document>(SERVICES)
        .update_one(
            doc! {"slug":engine::SERVICE_SLUG},
            doc! {"$set":{"base_url":format!("http://{address}")}},
        )
        .await
        .unwrap();
    assert_eq!(
        put_binding(
            State(state.clone()),
            Path("bnd_turns".into()),
            bearer(&key),
            Json(binding_body(&key, OWNER)),
        )
        .await
        .status(),
        StatusCode::OK
    );
    ensure_org_partition(&state, &key).await;
    flags::set_platform_override(
        &state.db,
        flags::NYXBOT_THREAD_FOLLOW_FLAG_KEY,
        &flags::FlagTarget::Global,
        true,
        OWNER,
    )
    .await
    .unwrap();

    // The gateway follow path resolves a Lark adapter before it reads the
    // retained source. The test adapter performs no provider I/O here.
    let platform = wiremock::MockServer::start().await;
    let gateway = wiremock::MockServer::start().await;
    let mut service = crate::models::downstream_service::test_helpers::dummy_service();
    service.id = Uuid::new_v4().to_string();
    service.slug = "cmaeg".into();
    service.requires_user_credential = false;
    service.service_category = "internal".into();
    service.base_url = gateway.uri();
    state
        .db
        .collection::<DownstreamService>(SERVICES)
        .insert_one(service)
        .await
        .unwrap();
    wiremock::Mock::given(wiremock::matchers::method("PUT"))
        .respond_with(|request: &wiremock::Request| {
            let body: Value = request.body_json().unwrap();
            wiremock::ResponseTemplate::new(200).set_body_json(json!({
                "version": body["expected_version"].as_i64().unwrap() + 1,
                "definition": body
            }))
        })
        .mount(&gateway)
        .await;
    wiremock::Mock::given(wiremock::matchers::path(
        "/open-apis/auth/v3/tenant_access_token/internal",
    ))
    .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
        "code":0,"tenant_access_token":"test-token","expire":7200
    })))
    .mount(&platform)
    .await;
    thread_follow::TEST_ADAPTERS.lock().unwrap().insert(
        row.channel_bot_id.clone(),
        Arc::new(
            crate::services::channel_adapters::lark::LarkFamilyAdapter::media_test_adapter(
                &platform.uri(),
                "lark",
            ),
        ),
    );

    let parent_partition = chats::group_partition("oc_chat", None);
    let parent = chats::record_chat(
        &state,
        &row,
        &parent_partition,
        &chats::ChatFacts {
            kind: "group",
            chat_id: "oc_chat".into(),
            thread_id: None,
            owner: true,
            title: Some("Trace group".into()),
        },
        None,
    )
    .await
    .unwrap();
    state
        .db
        .collection::<bson::Document>(THREADS)
        .update_one(
            doc! {"_id":&parent.id},
            doc! {"$set":{"members":"everyone","threads":if followed {"follow"} else {"off"}}},
        )
        .await
        .unwrap();

    if route_retry {
        let settings = chats::ChatSettings {
            notice_language: Some("zh-CN".into()),
            ..Default::default()
        };
        chats::update_chat(&state, OWNER, &parent.id, &settings)
            .await
            .unwrap();
    }

    let mut event_id = Uuid::new_v4().to_string();
    let facts = ChannelThreadFacts {
        version: 1,
        kind: ThreadKind::Native,
        chat_id: "oc_chat".into(),
        message_id: "om_message".into(),
        root_id: Some("om_root".into()),
        native_thread_id: Some("omt_thread".into()),
        sender_kind: ThreadSenderKind::Human,
        address: ThreadAddress::Mention,
        ..Default::default()
    };
    let inbound = InboundMessage {
        embedded_attachments: Vec::new(),
        embedded_attachments_omitted: 0,
        platform_message_id: facts.message_id.clone(),
        conversation_id: facts.chat_id.clone(),
        conversation_type: "group".into(),
        sender_platform_id: "guest-sender".into(),
        sender_display_name: Some("Visitor".into()),
        content_type: "text".into(),
        text: Some("Hello from a followed thread".into()),
        attachments: vec![],
        reply_to_platform_message_id: None,
        thread_id: facts.native_thread_id.clone(),
        raw_data: json!({}),
    };
    let mut source = crate::services::channel_relay_service::inbound_metadata(
        &row.channel_bot_id,
        row.route_id.as_deref().unwrap(),
        &org_id,
        "lark",
        &inbound,
        &row.route_api_key_id,
        &event_id,
    );
    source.thread_context = Some(facts.clone());
    state
        .db
        .collection::<ChannelMessage>(crate::models::channel_message::COLLECTION_NAME)
        .insert_one(&source)
        .await
        .unwrap();

    let route = crate::services::channel_routing_service::resolve_agent(
        &state.db,
        &row.channel_bot_id,
        "oc_chat",
        Some("guest-sender"),
        &org_id,
    )
    .await
    .unwrap()
    .expect("thread fixture must have an eligible live relay route");
    assert_eq!(route.api_key_id, row.route_api_key_id);
    assert_eq!(route.conversation.id, source.conversation_id);

    let mut body = event("Hello from a followed thread", "guest-sender", &event_id);
    body["conversation"] = json!(PARTITION);
    body["event_context"]["conversation_id"] = json!(PARTITION);
    let activity = &mut body["event_context"]["activity"];
    activity["source"] = json!({
        "type":"nyxid_relay","platform":"lark","route_id":row.route_id
    });
    activity["conversation"] = json!({"id":"oc_chat","kind":"group"});
    activity["actor"] = json!({"id":"guest-sender","display_name":"Visitor","kind":"human"});
    activity["kind"]["mentions_bot"] = json!(true);
    activity["thread"] = serde_json::to_value(&facts).unwrap();
    activity["event_id"] = json!(event_id);

    async fn next_source(
        state: &AppState,
        source: &mut ChannelMessage,
        body: &mut Value,
        text: &str,
    ) -> String {
        let id = Uuid::new_v4().to_string();
        let message = format!("om_{}", Uuid::new_v4().simple());
        source.id = id.clone();
        source.platform_message_id = Some(message.clone());
        source.thread_context.as_mut().unwrap().message_id = message.clone();
        state
            .db
            .collection::<ChannelMessage>(crate::models::channel_message::COLLECTION_NAME)
            .insert_one(&*source)
            .await
            .unwrap();
        body["metadata"]["cmaeg.event"] = json!(id);
        body["event_context"]["activity"]["event_id"] = json!(id);
        body["event_context"]["activity"]["thread"]["message_id"] = json!(message);
        body["input"][0]["content"][0]["text"] = json!(text);
        body["event_context"]["activity"]["kind"]["text"] = json!(text);
        id
    }
    let records = state
        .db
        .collection::<bson::Document>(crate::services::assistant_service_execution::COLLECTION);
    if failed_record {
        records.insert_one(doc! {"_id":"old-failed-setup","kind":crate::services::assistant_guest_model_setup::KIND,
            "user_id":&org_id,"agent_id":&agent.id,"profile":&agent.model,"status":"failed",
            "reason":"model_connection_unavailable","claim":"old-claim","model_failures":0_i64,
            "until":bson::DateTime::from_chrono(Utc::now()+ChronoDuration::seconds(60)),
            "expires_at":bson::DateTime::from_chrono(Utc::now()+ChronoDuration::days(7))}).await.unwrap();
        let refused = body_text(Box::pin(respond(&state, &key, &body, &event_id)).await).await;
        assert!(!refused.contains("Organization answer"));
        assert!(observations.lock().await.is_empty());
        let unchanged = records
            .find_one(doc! {"_id":"old-failed-setup"})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.get_str("claim"), Ok("old-claim"));
        assert_eq!(unchanged.get_str("status"), Ok("failed"));
        assert_eq!(
            state
                .db
                .collection::<bson::Document>(CONVERSATIONS)
                .count_documents(doc! {"user_id":&org_id,"guest_model_setup":true})
                .await
                .unwrap(),
            0,
            "backoff must not start hidden setup"
        );
        // Simulate elapsed time only; the next guest request owns the automatic retry.
        records.update_one(doc! {"_id":"old-failed-setup"},doc! {"$set":{"until":bson::DateTime::from_chrono(Utc::now()-ChronoDuration::seconds(1))}}).await.unwrap();
        event_id = next_source(&state, &mut source, &mut body, "First guest after backoff").await;
    }
    let pending_notice = Notice::Pending.text(route_retry.then_some(NoticeLanguage::Simplified));
    if followed {
        let pending_content = json!({"text":pending_notice}).to_string();
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/open-apis/im/v1/messages/om_root/reply"))
            .and(wiremock::matchers::body_partial_json(json!({"reply_in_thread":true})))
            .respond_with(move |request: &wiremock::Request| {
                let body: Value = request.body_json().unwrap();
                if body["content"].as_str() == Some(pending_content.as_str()) {
                    capacity_notice.notify_one();
                }
                wiremock::ResponseTemplate::new(200).set_body_json(json!({
                    "code":0,"data":{"message_id":format!("om_guest_answer_{}",Uuid::new_v4().simple())}}))
            })
            .mount(&platform).await;
    }
    let mut checked_requests = 0;
    let mut group_conversation = None;
    let mut private_conversation = None;
    for phase in 0..3 {
        if phase == 1 {
            let partition = "conv_00000000000000000000000000002454";
            assert_eq!(
                put_conversation(
                    State(state.clone()),
                    Path(("bnd_turns".into(), partition.into())),
                    bearer(&key)
                )
                .await
                .status(),
                StatusCode::OK
            );
            let id = Uuid::new_v4().to_string();
            let mut private = event("Guest DM between group mentions", "guest-sender", &id);
            private["conversation"] = json!(partition);
            private["event_context"]["conversation_id"] = json!(partition);
            private["event_context"]["activity"]["source"] =
                body["event_context"]["activity"]["source"].clone();
            private["event_context"]["activity"]["conversation"] =
                json!({"id":"oc_private","kind":"private"});
            let answer = body_text(Box::pin(respond(&state, &key, &private, &id)).await).await;
            assert!(answer.contains("Organization answer"), "{answer}");
            private_conversation = state
                .db
                .collection::<NyxbotEvent>(EVENTS)
                .find_one(doc! {"event_id":id})
                .await
                .unwrap()
                .unwrap()
                .conversation_id;
            assert_ne!(private_conversation, group_conversation);
            continue;
        }
        if phase == 2 {
            event_id = next_source(&state, &mut source, &mut body, "Group mention after DM").await;
        }
        let response = body_text(Box::pin(respond(&state, &key, &body, &event_id)).await).await;
        assert!(
            response.contains("Organization answer"),
            "{response}; calls={:?}",
            observations.lock().await
        );
        assert_eq!(
            response.contains("\"thread_reply\":true"),
            followed,
            "{response}"
        );
        let event = state
            .db
            .collection::<NyxbotEvent>(EVENTS)
            .find_one(doc! {"event_id":&event_id})
            .await
            .unwrap()
            .unwrap();
        if route_retry {
            assert_eq!(
                event.delivery.as_ref().unwrap().notice_language,
                Some(NoticeLanguage::Simplified)
            );
        }
        assert!(event.turn_id.is_some());
        let guest = state
            .db
            .collection::<AssistantConversation>(CONVERSATIONS)
            .find_one(doc! {"_id":&event.conversation_id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(guest.user_id, org_id);
        assert!(guest.guest_turn);
        assert_eq!(guest.channel.as_ref().unwrap().thread.is_some(), followed);
        group_conversation = event.conversation_id.clone();
        assert_ne!(group_conversation, private_conversation);
        if followed {
            assert_eq!(event.conversation_id, event.resolved_conversation_id);
            let binding = guest.channel.as_ref().unwrap().thread.as_ref().unwrap();
            let child = state
                .db
                .collection::<NyxbotThread>(THREADS)
                .find_one(doc! {"_id":&binding.child_id,"record_scope":follow::SCOPE})
                .await
                .unwrap()
                .unwrap();
            assert_ne!(child.follow.context_status.as_deref(), Some("pending"));
            let (headers, jti) =
                gateway_thread_tests::thread_reply_headers(&state, &row, &event_id);
            if phase == 2 {
                let mut guest = guest.clone();
                gateway_thread_tests::settled_result_turn(&state, &mut guest).await;
                Box::pin(deliver_to_for(
                    &state,
                    &guest,
                    guest.channel.as_ref().unwrap(),
                    "Guest supplemental result",
                    None,
                    supplemental::Purpose::TeamResult,
                ))
                .await;
                assert_eq!(
                    state
                        .db
                        .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                        .count_documents(doc! {
                            "event_type":"nyxbot_channel_supplemental_delivery",
                            "event_data.conversation_id":&guest.id,
                            "event_data.channel_event_id":&event.id,
                            "event_data.purpose":"team_result",
                            "event_data.outcome":"confirmed",
                            "event_data.egress":"local_relay",
                        })
                        .await
                        .unwrap(),
                    1
                );
                assert_eq!(
                    state
                        .db
                        .collection::<bson::Document>("reply_token_uses")
                        .count_documents(doc! {"_id":&jti})
                        .await
                        .unwrap(),
                    0
                );
            }
            let posted = Box::pin(gateway_thread_tests::post_thread_answer(
                &state, &row, &event_id, &headers,
            ))
            .await;
            assert_eq!(
                posted.status(),
                StatusCode::OK,
                "{}",
                body_text(posted).await
            );
            let requests = platform.received_requests().await.unwrap();
            let mut sends = requests[checked_requests..]
                .iter()
                .filter(|r| r.url.path() == "/open-apis/im/v1/messages/om_root/reply")
                .map(|r| {
                    let body: Value = r.body_json().unwrap();
                    assert_eq!(body["reply_in_thread"], true);
                    assert_eq!(body["msg_type"], "text");
                    serde_json::from_str::<Value>(body["content"].as_str().unwrap()).unwrap()
                })
                .peekable();
            checked_requests = requests.len();
            // Slow engine admission can send one capacity notice before the thread answer.
            let notice = sends.next_if(|content| content == &json!({"text":pending_notice}));
            if case == GuestGroupCase::SlowAdmission {
                assert!(
                    notice.is_some(),
                    "expected a capacity notice for phase {phase}"
                );
            }
            if phase == 2 {
                assert_eq!(
                    sends.next(),
                    Some(json!({"text":"Guest supplemental result"}))
                );
            }
            assert_eq!(
                sends.collect::<Vec<_>>(),
                [json!({"text":"Answer in the original thread"})]
            );
            let listed = thread_controls::list(&state, OWNER, &row.id, None, &Default::default())
                .await
                .unwrap();
            assert!(
                listed["threads"][0]["conversation_id"].is_null(),
                "guest execution must not become the admin's private lane"
            );
        }
        if phase == 0 {
            await_callbacks(&mut completed, if route_retry { 4 } else { 2 }).await;
            assert_eq!(
                observations.lock().await.len(),
                if route_retry { 4 } else { 2 },
                "cold setup and guest, with optional forced setup/retry"
            );
        }
    }
    await_callbacks(&mut completed, if route_retry { 6 } else { 4 }).await;
    let seen = observations.lock().await.clone();
    assert_eq!(
        seen.len(),
        if route_retry { 6 } else { 4 },
        "setup and guest attempts: {seen:?}"
    );
    assert_eq!(
        seen.iter().filter(|call| call["setup"] == true).count(),
        if route_retry { 2 } else { 1 }
    );
    assert_eq!(seen[0]["setup"], true);
    assert_eq!(
        seen[0]["input"],
        crate::services::assistant_guest_model_setup::INSTRUCTION
    );
    assert_eq!(seen[0]["contexts"], json!([]));
    assert!(seen[0]["persisted_context"].is_null());
    for call in &seen {
        assert_eq!(call["actor"], org_id);
    }
    let refused: Vec<_> = seen.iter().filter(|call| call["status"] != 200).collect();
    assert_eq!(refused.len(), usize::from(route_retry));
    if route_retry {
        let repaired = &seen[3];
        assert_eq!(refused[0]["conversation_id"], repaired["conversation_id"]);
        assert_eq!(repaired["status"], 200);
        assert_ne!(
            refused[0]["request_key"], repaired["request_key"],
            "the repaired model execution must not replay the rejected request"
        );
        let Json(health) = crate::handlers::channel_bots::health(
            State(state.clone()),
            crate::test_utils::test_auth_user(OWNER),
            Path(row.channel_bot_id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(
            health.diagnostics.inbound_outcomes["guest_model_route_mismatch"].count,
            1
        );
        assert!(
            refused[0]["body"]
                .as_str()
                .unwrap()
                .contains("guest_model_route_required")
        );
    }
    for setup in seen.iter().filter(|call| call["setup"] == true) {
        let id = setup["conversation_id"].as_str().unwrap();
        let settled=state.db.collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
            .find_one(doc! {"event_type":"assistant_turn_failed","event_data.conversation_id":id,"event_data.code":"cancelled"}).await.unwrap();
        assert!(
            settled.is_some(),
            "setup must stop through real settlement: {id}"
        );
    }
    let ready=records.find_one(doc! {"kind":crate::services::assistant_guest_model_setup::KIND,"user_id":&org_id,"agent_id":&agent.id}).await.unwrap().unwrap();
    assert_eq!(ready.get_str("status"), Ok("ready"));
    assert_ne!(ready.get_str("claim"), Ok("old-claim"));
    assert!(ready.get_document("route").is_ok());
    assert_eq!(
        state
            .db
            .collection::<bson::Document>(CONVERSATIONS)
            .count_documents(doc! {"user_id":&org_id,"guest_model_setup":true})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        state
            .db
            .collection::<bson::Document>("assistant_agent_credentials")
            .count_documents(doc! {"conversation_id":seen[0]["conversation_id"].as_str().unwrap()})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        state
            .db
            .collection::<bson::Document>("api_keys")
            .count_documents(doc! {"_id":seen[0]["api_key_id"].as_str().unwrap(),"is_active":true})
            .await
            .unwrap(),
        0
    );
    let usage: Vec<crate::models::usage_meter::UsageMeterRow> = state
        .db
        .collection("usage_meter")
        .find(doc! {"service_slug":"fixture-model"})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(usage.len(), if route_retry { 5 } else { 4 });
    assert!(
        usage
            .iter()
            .all(|u| u.billing_owner_id == org_id && u.org_channel_guest.is_some())
    );
    assert_eq!(
        state
            .db
            .collection::<bson::Document>("billing_wallet")
            .count_documents(doc! {"owner_id":OWNER})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        state
            .db
            .collection::<bson::Document>("assistant_acknowledgements")
            .count_documents(doc! {"user_id":&org_id})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        state
            .db
            .collection::<bson::Document>(EVENTS)
            .count_documents(doc! {"channel_id":&row.id,"guest_setup_payload":{"$exists":true}})
            .await
            .unwrap(),
        0,
        "waiting guest sources must be consumed"
    );
    crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
        .lock()
        .unwrap()
        .remove(&row.channel_bot_id);
    thread_follow::TEST_ADAPTERS
        .lock()
        .unwrap()
        .remove(&row.channel_bot_id);
    server.abort();
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn qa_cold_org_guest_followed_group_then_dm_then_group_delivers_and_bills_org() {
    Box::pin(org_guest_group_dm_group(GuestGroupCase::Followed)).await;
}
#[tokio::test]
async fn slow_org_guest_admission_sends_one_thread_answer_after_capacity_notice() {
    Box::pin(org_guest_group_dm_group(GuestGroupCase::SlowAdmission)).await;
}

#[tokio::test]
async fn cold_org_guest_group_without_thread_binding_initializes_and_bills_org() {
    Box::pin(org_guest_group_dm_group(GuestGroupCase::Unfollowed)).await;
}
#[tokio::test]
async fn failed_org_guest_setup_respects_backoff_then_recovers_on_next_thread_guest() {
    Box::pin(org_guest_group_dm_group(GuestGroupCase::FailedSetup)).await;
}

#[tokio::test]
async fn cold_org_guest_thread_route_drift_forces_setup_and_retries_same_guest() {
    Box::pin(org_guest_group_dm_group(GuestGroupCase::RouteDrift)).await;
}

#[tokio::test]
async fn org_channel_native_discord_recovery_keeps_member_identity_and_refuses_revoked_member() {
    let (state, calls, server) = setup("org_channel_native_discord").await;
    let (row, key, agent, org_id) = org_channel(&state, true).await;
    let member = Uuid::new_v4().to_string();
    state
        .db
        .collection(USERS)
        .insert_one(test_user(&member, UserType::Person))
        .await
        .unwrap();
    state
        .db
        .collection("org_memberships")
        .insert_one(crate::test_utils::test_membership(
            &org_id,
            &member,
            crate::models::org_membership::OrgRole::Member,
            None,
        ))
        .await
        .unwrap();
    let challenge = org::links::issue(&state.db, &member, &row).await.unwrap();
    let observed = body_text(
        respond(
            &state,
            &key,
            &native_tests::native_event(&row, "700", challenge["code"].as_str().unwrap()),
            "700",
        )
        .await,
    )
    .await;
    assert!(observed.contains("Return to NyxID"), "{observed}");
    org::links::confirm(&state.db, &member, &row, challenge["id"].as_str().unwrap())
        .await
        .unwrap();
    let event = native_tests::native_event(&row, "701", "Member's native request");
    let response = respond(&state, &key, &event, "701").await;
    assert_eq!(response.status(), StatusCode::OK);
    let response_id = response.headers()["x-cma-response-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let answer = body_text(response).await;
    assert!(answer.contains("Here is your answer"), "{answer}");
    assert_eq!(calls.lock().await.len(), 1);
    {
        let observed = calls.lock().await;
        let contexts = turn_context_tests::contexts(&observed[0]);
        assert_eq!(contexts.len(), 1);
        assert_eq!(contexts[0]["identity"]["platform"], "discord");
        assert_eq!(
            contexts[0]["identity"]["channel_bot_id"],
            row.channel_bot_id
        );
        assert_eq!(contexts[0]["sender"]["classification"], "org_member");
        assert_eq!(contexts[0]["sender"]["kind"], "human");
        assert!(
            !observed[0]["input"]
                .as_str()
                .unwrap()
                .contains("NyxID verified this sender as the owner.")
        );
    }
    let stored = state
        .db
        .collection::<AssistantConversation>(CONVERSATIONS)
        .find_one(doc! {"user_id":&member,"agent_id":&agent.id})
        .await
        .unwrap()
        .unwrap();
    assert!(stored.channel.is_none());
    assert!(
        super::repeated_question(
            &state,
            &row,
            &stored.id,
            "already-settled",
            stored.reply_channel.as_ref().unwrap(),
            None,
        )
        .await
        .unwrap()
        .is_none(),
        "repeat detection must read the actor's conversation, not the transport admin's"
    );
    let source = state
        .db
        .collection::<NyxbotEvent>(EVENTS)
        .find_one(
            doc! {"_id":stored.reply_channel.as_ref().unwrap().native_event_id.as_ref().unwrap()},
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(source.event_id, "discord:100:701");
    assert!(
        crate::services::nyxbot_response_recovery::load(&state.db, &row, &response_id)
            .await
            .unwrap()
            .is_some()
    );
    let retry = body_text(respond(&state, &key, &event, "701").await).await;
    assert!(retry.contains("Here is your answer"));
    assert_eq!(calls.lock().await.len(), 1);
    let gateway = wiremock::MockServer::start().await;
    let mut service = crate::models::downstream_service::test_helpers::dummy_service();
    service.id = Uuid::new_v4().to_string();
    service.slug = GATEWAY_SLUG.into();
    service.base_url = gateway.uri();
    state
        .db
        .collection::<DownstreamService>(SERVICES)
        .insert_one(service)
        .await
        .unwrap();
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path(
            "/events/opaque-native-ref/replies",
        ))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .set_body_json(json!({"delivery":{"outcome":"confirmed"}})),
        )
        .expect(1)
        .mount(&gateway)
        .await;
    native_responses::send_update(
        &state,
        &row,
        stored.reply_channel.as_ref().unwrap(),
        &stored.id,
        "Member update",
    )
    .await
    .unwrap();
    crate::services::org_service::revoke_membership(&state.db, &org_id, &member)
        .await
        .unwrap();
    assert!(
        crate::services::nyxbot_response_recovery::load(&state.db, &row, &response_id)
            .await
            .is_err()
    );
    assert_eq!(calls.lock().await.len(), 1);
    assert!(
        native_responses::send_update(
            &state,
            &row,
            stored.reply_channel.as_ref().unwrap(),
            &stored.id,
            "Revoked update"
        )
        .await
        .is_err()
    );
    assert_eq!(gateway.received_requests().await.unwrap().len(), 1);
    server.abort();
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_channel_signed_relay_uses_verified_actor_and_deduplicates() {
    let (state, calls, server) = setup("org_channel_relay_identity").await;
    let (mut row, _, agent, org_id) = org_channel(&state, false).await;
    row.transport = "direct".into();
    row.platform = "lark".into();
    state
        .db
        .collection::<bson::Document>("channel_bots")
        .update_one(
            doc! {"_id":&row.channel_bot_id},
            doc! {"$set":{"platform":"lark"}},
        )
        .await
        .unwrap();
    state
        .db
        .collection::<bson::Document>("channel_conversations")
        .update_one(
            doc! {"_id":&row.route_id},
            doc! {"$set":{"platform":"lark"}},
        )
        .await
        .unwrap();
    state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .replace_one(doc! {"_id":&row.id}, &row)
        .await
        .unwrap();
    let challenge = org::links::issue(&state.db, OWNER, &row).await.unwrap();
    for (id, text) in [
        ("verify", challenge["code"].as_str().unwrap()),
        ("question", "Relay member request"),
    ] {
        let body = json!({"message_id":id,"correlation_id":format!("relay-{id}"),"platform":"lark",
            "agent":{"api_key_id":row.route_api_key_id,"name":"route"},
            "conversation":{"id":row.route_id,"platform_id":"org-private","type":"private"},
            "sender":{"platform_id":"org-member"},"content":{"type":"text","text":text},
            "raw_platform_data":{"event":{"sender":{"sender_type":"user"}}}});
        store_direct_source(&state, &row, &body).await;
        let bytes = serde_json::to_vec(&body).unwrap();
        let token = crate::crypto::jwt::generate_relay_callback_token(
            &state.jwt_keys,
            &state.config,
            &format!("relay-{id}"),
            &row.route_api_key_id,
            id,
            "lark",
            &sha256_hex(&bytes),
        )
        .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-nyxid-callback-token", token.parse().unwrap());
        // A producer cannot forge a member event without NyxID's signed envelope.
        assert_eq!(
            relay_callback(
                State(state.clone()),
                Path(row.id.clone()),
                HeaderMap::new(),
                Bytes::from(bytes.clone())
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
        let (_watch, done) = watch_relay_callback(&row.id, id);
        assert_eq!(
            relay_callback(
                State(state.clone()),
                Path(row.id.clone()),
                headers.clone(),
                Bytes::from(bytes.clone())
            )
            .await
            .status(),
            StatusCode::ACCEPTED
        );
        tokio::time::timeout(std::time::Duration::from_secs(20), done)
            .await
            .unwrap()
            .unwrap();
        if id == "verify" {
            assert!(calls.lock().await.is_empty());
            org::links::confirm(&state.db, OWNER, &row, challenge["id"].as_str().unwrap())
                .await
                .unwrap();
        } else {
            assert_eq!(calls.lock().await.len(), 1);
            assert_eq!(
                relay_callback(
                    State(state.clone()),
                    Path(row.id.clone()),
                    headers,
                    Bytes::from(bytes)
                )
                .await
                .status(),
                StatusCode::ACCEPTED
            );
            assert_eq!(calls.lock().await.len(), 1);
        }
    }
    let conversation = state.db.collection::<AssistantConversation>(CONVERSATIONS)
        .find_one(doc! {"user_id":OWNER,"agent_id":&agent.id,"reply_channel.org_execution":{"$type":"object"}})
        .await.unwrap().unwrap();
    assert_eq!(
        conversation.agent_owner_id.as_deref(),
        Some(org_id.as_str())
    );
    assert!(conversation.channel.is_none() && !conversation.guest_turn);
    assert!(conversation.active_turn.is_none());
    let reply = state
        .db
        .collection::<bson::Document>("assistant_messages")
        .find_one(doc! {"conversation_id":&conversation.id,"role":"assistant"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.get_str("text").unwrap(), "Here is your answer");
    {
        let observed = calls.lock().await;
        let contexts = turn_context_tests::contexts(&observed[0]);
        assert_eq!(contexts.len(), 1);
        assert_eq!(contexts[0]["identity"]["platform"], "lark");
        assert_eq!(
            contexts[0]["identity"]["channel_bot_id"],
            row.channel_bot_id
        );
        assert_eq!(contexts[0]["sender"]["classification"], "org_member");
        assert_eq!(contexts[0]["sender"]["kind"], "human");
        assert!(
            observed[0]["input"]
                .as_str()
                .unwrap()
                .contains("The linking administrator supplies transport only")
        );
    }
    server.abort();
    state.db.drop().await.unwrap();
}

#[path = "nyxbot_org_access_tests.rs"]
mod access_tests;

#[tokio::test]
async fn supplemental_org_specialist_uses_org_route_and_admitted_member() {
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path_regex};
    Box::pin(async {
        let (state,_,server)=setup("supplemental_org_specialist").await;
        let (channel,key,agent,org_id)=org_channel(&state,false).await;
        put_binding(State(state.clone()),Path("bnd_turns".into()),bearer(&key),Json(binding_body(&key,OWNER))).await;
        ensure_org_partition(&state,&key).await;
        let challenge=org::links::issue(&state.db,OWNER,&channel).await.unwrap();
        org::links::receive(&state.db,&channel,"7",challenge["code"].as_str().unwrap(),None).await.unwrap();
        org::links::confirm(&state.db,OWNER,&channel,challenge["id"].as_str().unwrap()).await.unwrap();
        state.db.collection::<bson::Document>("channel_messages").insert_one(doc!{"_id":"org-source","conversation_id":&channel.route_id,"user_id":&org_id,"channel_bot_id":&channel.channel_bot_id,"direction":"inbound","platform":"telegram","platform_conversation_id":"chat-1","platform_message_id":"42","sender_platform_id":"7","agent_api_key_id":&channel.route_api_key_id,"content_type":"text","created_at":bson::DateTime::now()}).await.unwrap();
        assert!(body_text(Box::pin(respond(&state,&key,&event("request","7","org-source"),"org-source")).await).await.contains("Here is your answer"));
        let event=state.db.collection::<NyxbotEvent>(EVENTS).find_one(doc!{"channel_id":&channel.id,"event_id":"org-source"}).await.unwrap().unwrap();
        let mut conversation=engine::get(&state.db,OWNER,event.conversation_id.as_deref().unwrap()).await.unwrap();
        let origin=event.delivery.as_ref().unwrap().origin.clone();
        assert_eq!(origin.org_execution.as_ref().unwrap().actor_id,OWNER);
        assert_eq!(conversation.agent_id.as_deref(),Some(agent.id.as_str()));
        conversation.active_turn=Some(bson::from_document(doc!{"turn_id":&event.turn_id,"origin":"channel","asked_from":bson::to_bson(&origin).unwrap(),"channel_event_id":&event.id,"started_at":bson::DateTime::now(),"stop_requested":false}).unwrap());
        set_bot_secrets(&state, &channel, doc! {}, &[(BotSecret::Token, b"test-token")]).await;
        let platform=MockServer::start().await;
        Mock::given(path_regex("/bot.*/sendMessage")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true,"result":{"message_id":43}}))).mount(&platform).await;
        crate::handlers::channel_relay::TEST_REPLY_ADAPTERS.lock().unwrap().insert(channel.channel_bot_id.clone(),Arc::new(crate::services::channel_adapters::telegram::TelegramAdapter::media_test_adapter(&platform.uri())));
        deliver_to_for(&state,&conversation,&origin,"notice",None,supplemental::Purpose::MachineDesktopNotice).await;
        assert_eq!(platform.received_requests().await.unwrap().len(),1);
        state.db.collection::<bson::Document>("org_memberships").update_one(doc!{"org_user_id":&org_id,"member_user_id":OWNER},doc!{"$set":{"revoked_at":bson::DateTime::now()}}).await.unwrap();
        deliver_to_for(&state,&conversation,&origin,"revoked",None,supplemental::Purpose::MachineDesktopNotice).await;
        assert_eq!(platform.received_requests().await.unwrap().len(),1);
        server.abort();state.db.drop().await.unwrap();
    }).await;
}

#[tokio::test]
async fn org_guest_defaults_running_member_turn_survives_policy_switch_and_delivers() {
    Box::pin(async {
        let (state, _, old_server) = setup("org_defaults_member_in_flight").await;
        let (row, key, agent, org_id) = org_channel(&state, false).await;
        let member = Uuid::new_v4().to_string();
        state.db.collection(USERS).insert_one(test_user(&member, UserType::Person)).await.unwrap();
        state.db.collection("org_memberships").insert_one(crate::test_utils::test_membership(
            &org_id, &member, crate::models::org_membership::OrgRole::Member, None
        )).await.unwrap();
        let challenge = org::links::issue(&state.db, &member, &row).await.unwrap();
        assert!(org::links::receive(&state.db, &row, "member-sender", challenge["code"].as_str().unwrap(), None).await.unwrap());
        org::links::confirm(&state.db, &member, &row, challenge["id"].as_str().unwrap()).await.unwrap();
        assert_eq!(put_binding(State(state.clone()), Path("bnd_turns".into()), bearer(&key), Json(binding_body(&key, OWNER))).await.status(), StatusCode::OK);
        ensure_org_partition(&state, &key).await;
        let entered = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        let reached = entered.clone();
        let release = resume.clone();
        let upstream = Router::new().route("/v1/responses", post(move || {
            let reached = reached.clone(); let release = release.clone();
            async move {
                reached.notify_one();
                release.notified().await;
                let session = format!("conv_{}",Uuid::new_v4().simple());
                axum::response::Sse::new(futures::stream::once(async move {
                    Ok::<_,Infallible>(Event::default().data(json!({"type":"response.completed","sequence_number":1,
                        "response":{"id":format!("resp_{}_{}",&session[5..],Uuid::new_v4().simple()),"conversation":{"id":session},"status":"completed",
                        "output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Member work survived the default"}]}]}}).to_string()))
                })).into_response()
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener,upstream).await.unwrap(); });
        state.db.collection::<bson::Document>(SERVICES).update_one(doc! {"slug":engine::SERVICE_SLUG},doc! {"$set":{"base_url":format!("http://{address}")}}).await.unwrap();
        state.db.collection::<bson::Document>(CHANNELS).update_one(doc! {"_id":&row.id},doc! {"$unset":{"private_chats":""}}).await.unwrap();
        let run_state = state.clone();
        let request = tokio::spawn(Box::pin(async move {
            body_text(respond(&run_state,&key,&event("Keep working","member-sender","member-across-default"),"member-across-default").await).await
        }));
        tokio::time::timeout(std::time::Duration::from_secs(10),entered.notified()).await.unwrap();
        let before:AssistantConversation = state.db.collection(CONVERSATIONS).find_one(doc! {"user_id":&member,"agent_id":&agent.id,"active_turn":{"$type":"object"}}).await.unwrap().unwrap();
        let origin = before.reply_channel.as_ref().or(before.channel.as_ref()).unwrap();
        org::defaults::sweep(&state.db).await.unwrap();
        let changed = load_channel(&state, OWNER, &row.id).await.unwrap();
        assert!(changed.org_specialist.as_ref().unwrap().guests.enabled);
        assert_eq!(changed.private_chats.as_deref(),Some("everyone"));
        assert!(changed.execution_policy_revision > row.execution_policy_revision);
        assert_eq!(changed.org_specialist.as_ref().unwrap().revision,row.org_specialist.as_ref().unwrap().revision);
        org::validate(&state.db,origin,&member,&agent.id).await.unwrap();
        let after:AssistantConversation = state.db.collection(CONVERSATIONS).find_one(doc! {"_id":&before.id}).await.unwrap().unwrap();
        assert_eq!(after.active_turn.as_ref().unwrap().turn_id,before.active_turn.as_ref().unwrap().turn_id);
        assert!(!after.active_turn.as_ref().unwrap().stop_requested);
        assert_eq!(after.credential_api_key_id,before.credential_api_key_id);
        resume.notify_one();
        let answer = tokio::time::timeout(std::time::Duration::from_secs(10),request).await.unwrap().unwrap();
        assert!(answer.contains("Member work survived the default"),"{answer}");
        let settled:AssistantConversation = state.db.collection(CONVERSATIONS).find_one(doc! {"_id":&before.id}).await.unwrap().unwrap();
        assert!(settled.active_turn.is_none());
        server.abort(); old_server.abort(); state.db.drop().await.unwrap();
    }).await;
}

#[tokio::test]
async fn ac3b_iii_ac3c_unverified_org_specialist_requires_live_admin() {
    use crate::handlers::nyxbot::gateway_retry::{RetryCaller, retry, retry_channel};
    let (state, _, server) = setup("ac3c_3176_org_admin").await;
    let _server = tokio_util::task::AbortOnDropHandle::new(server);
    let (row, _, _, org_id) = org_channel(&state, true).await;
    state.db.collection::<NyxbotChannel>(CHANNELS).update_one(doc!{"_id":&row.id},doc!{"$set":{
        "transport":"direct","owner_sender_ids":[],"gateway_native_activation":"discord_message_content_intent_required"},
        "$unset":{"gateway_attempted_at":"","gateway_setup_release_id":"","gateway_source":"",
            "gateway_native_phase":"","gateway_channel_id":"","gateway_record_id":"","gateway_version":"",
            "binding_id":"","agent_api_key_id":"","agent_key_ciphertext":""}}).await.unwrap();
    state
        .db
        .collection::<bson::Document>("org_memberships")
        .update_one(
            doc! {"org_user_id":&org_id,"member_user_id":OWNER},
            doc! {"$set":{"role":"member"}},
        )
        .await
        .unwrap();
    let current = load_channel(&state, OWNER, &row.id).await.unwrap();
    assert!(matches!(
        org_access(&state, &current).await.unwrap(),
        OrgAccess::Lost
    ));
    let auth = crate::test_utils::test_auth_user(OWNER);
    let result = retry_channel(State(state.clone()), auth, Path(row.id.clone())).await;
    assert!(matches!(&result, Err(AppError::Forbidden(_))), "{result:?}");
    let assistant = retry(&state, OWNER, &row.id, RetryCaller::Assistant)
        .await
        .unwrap_err();
    assert!(
        matches!(&assistant, AppError::Forbidden(_) | AppError::NotFound(_))
            || matches!(&assistant, AppError::Conflict(code) if matches!(code.as_str(), "native_gateway_retry_not_available" | "owner_verification_required" | "org_access_lost")),
        "{assistant:?}"
    );
    enable_gateway_for(&state, "discord", OWNER).await;
    switch_to_gateway(&state).await.unwrap();
    let saved = state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .find_one(doc! {"_id":&row.id})
        .await
        .unwrap()
        .unwrap();
    assert_ne!(saved.transport, "gateway");
    assert!(saved.owner_sender_ids.is_empty());
    assert_eq!(saved.link_code_hash, row.link_code_hash);
    assert_eq!(state.db.collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME).count_documents(doc!{"event_type":"nyxbot_channel_transport_checked","event_data.owner_unverified_exception":true}).await.unwrap(),0);
}
