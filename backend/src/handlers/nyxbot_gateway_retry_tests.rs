use super::*;
use crate::models::audit_log::{AuditLog, COLLECTION_NAME as AUDIT};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

async fn audit_data(state: &AppState, event: &str, id: &str) -> Value {
    state
        .db
        .collection::<AuditLog>(AUDIT)
        .find_one(doc! {"event_type":event,"event_data.channel_agent_id":id})
        .await
        .unwrap()
        .unwrap()
        .event_data
        .unwrap()
}

async fn retry_http(state: &AppState, row: &NyxbotChannel) -> AppResult<Json<Value>> {
    Box::pin(gateway_retry::retry_channel(
        State(state.clone()),
        crate::test_utils::test_auth_user(OWNER),
        Path(row.id.clone()),
    ))
    .await
}

#[tokio::test]
async fn retry_2183_success_competes_once_and_preserves_binding_and_route() {
    for org_owned in [false, true] {
        let (mut state, _, server) = setup("retry2183_success").await;
        let _server = tokio_util::task::AbortOnDropHandle::new(server);
        let org = if org_owned {
            Some(add_org(&state).await)
        } else {
            None
        };
        let row = linked(&state, org.as_deref(), "discord").await;
        let (_identity, _guard) = native_discord_identity(&state, &row).await;
        let (calls, gateway) = mock_gateway(&mut state, Arc::new(AtomicBool::new(false))).await;
        let _gateway = tokio_util::task::AbortOnDropHandle::new(gateway);
        enable_gateway_for(&state, "discord", OWNER).await;
        due(&state, &row.id).await;
        let (a, b) = tokio::join!(retry_http(&state, &row), retry_http(&state, &row));
        assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
        let result = a.or(b).unwrap().0;
        assert_eq!(result["channel_agent"]["transport"], "gateway");
        assert_eq!(
            result["channel_agent"]["gateway_native_activation"],
            "pending_discovery"
        );
        assert!(
            result["channel_agent"]
                .get("gateway_next_retry_at")
                .is_none()
        );
        let moved = load_channel(&state, OWNER, &row.id).await.unwrap();
        assert_eq!(moved.agent_id, row.agent_id);
        assert_eq!(moved.route_id, row.route_id);
        assert_eq!(moved.owner_sender_ids, row.owner_sender_ids);
        assert_eq!(
            route(&state, &moved).await.user_id,
            org.as_deref().unwrap_or(OWNER)
        );
        assert_eq!(
            calls.lock().await.iter().filter(|c| c.0 == "POST").count(),
            1
        );
        let audit = audit_data(&state, "nyxbot_channel_native_gateway_retried", &row.id).await;
        assert_eq!(audit["transport"], "gateway");
        assert_eq!(audit["gateway_native_activation"], "pending_discovery");
        assert_eq!(audit["moved_to_gateway"], true);
        assert_eq!(audit["owner_unverified_exception"], false);
        assert_eq!(audit["trigger"], "owner");
    }
}

#[tokio::test]
async fn retry_2183_rejection_and_connect_fallback_report_real_transport_and_bounded_code() {
    for fresh in [false, true] {
        let (mut state, _, server) = setup("retry2183_rejected").await;
        let _server = tokio_util::task::AbortOnDropHandle::new(server);
        let row = linked(&state, None, "discord").await;
        let (_identity, _guard) = native_discord_identity(&state, &row).await;
        let (_, gateway) = mock_gateway(&mut state, Arc::new(AtomicBool::new(false))).await;
        let _gateway = tokio_util::task::AbortOnDropHandle::new(gateway);
        let cma = MockServer::start().await;
        Mock::given(path("/channel-capabilities")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"relay_authoring":{
            "native_discord_writes_enabled":true,"native_discord_auto_activation_enabled":true,"multi_consumer_writes_enabled":true}}))).expect(1).mount(&cma).await;
        Mock::given(method("POST")).and(path("/channels")).respond_with(ResponseTemplate::new(400).set_body_json(json!({"code":"discord.invalid_intents", "detail":"private upstream text https://secret.example"}))).expect(1).mount(&cma).await;
        state
            .db
            .collection::<DownstreamService>(SERVICES)
            .update_one(
                doc! {"slug":GATEWAY_SLUG},
                doc! {"$set":{"base_url":cma.uri()}},
            )
            .await
            .unwrap();
        enable_gateway_for(&state, "discord", OWNER).await;
        due(&state, &row.id).await;
        let (saved, event) = if fresh {
            state
                .db
                .collection::<NyxbotChannel>(CHANNELS)
                .delete_one(doc! {"_id":&row.id})
                .await
                .unwrap();
            state
                .db
                .collection::<bson::Document>(ROUTES)
                .delete_one(doc! {"_id":&row.route_id})
                .await
                .unwrap();
            let agent = crate::services::assistant_team_service::ensure_nyxbot(&state.db, OWNER)
                .await
                .unwrap();
            (
                Box::pin(connect(&state, OWNER, None, &row.channel_bot_id, &agent))
                    .await
                    .unwrap()
                    .0,
                "nyxbot_channel_connected",
            )
        } else {
            let result = retry_http(&state, &row).await.unwrap().0;
            assert_eq!(result["code"], "gateway_rejected_request");
            assert_eq!(result["moved_to_gateway"], false);
            (
                load_channel(&state, OWNER, &row.id).await.unwrap(),
                "nyxbot_channel_native_gateway_retried",
            )
        };
        assert_eq!(saved.transport, "direct");
        assert_eq!(
            saved.gateway_native_activation.as_deref(),
            Some("gateway_rejected_request")
        );
        let api = json!(ChannelAgentResponse::from(&saved));
        assert_eq!(
            api["gateway_native_activation_detail"],
            "discord.invalid_intents"
        );
        assert!(
            api["gateway_fallback_reason"]
                .as_str()
                .unwrap()
                .starts_with("NyxID relay selected; check channel health")
        );
        assert!(api["gateway_next_retry_at"].is_string());
        assert!(api["gateway_retry_available_at"].is_string());
        assert_eq!(
            api["gateway_next_retry_at"],
            json!(saved.gateway_attempted_at.unwrap() + ChronoDuration::hours(GATEWAY_RETRY_HOURS))
        );
        let mut legacy = saved.clone();
        legacy.gateway_attempted_at = None;
        assert_eq!(
            gateway_retry::next_automatic_retry(&legacy),
            legacy.gateway_fallback_at
        );
        let audit = audit_data(&state, event, &saved.id).await;
        assert_eq!(audit["transport"], "direct");
        assert_eq!(
            audit["gateway_native_activation"],
            "gateway_rejected_request"
        );
        assert_eq!(
            audit["gateway_native_activation_detail"],
            "discord.invalid_intents"
        );
        assert!(!audit.to_string().contains("private upstream"));
        assert!(!audit.to_string().contains("secret.example"));
        if !fresh {
            assert!(
                matches!(retry_http(&state,&saved).await,Err(AppError::Conflict(code)) if code == "native_gateway_retry_rate_limited")
            );
            assert_eq!(
                route(&state, &saved).await.agent_api_key_id,
                row.route_api_key_id
            );
        }
    }
}

#[tokio::test]
async fn retry_2183_preflight_refuses_no_owner_flag_off_answering_and_nonhuman_without_egress() {
    let (mut state, _, server) = setup("retry2183_guards").await;
    let _server = tokio_util::task::AbortOnDropHandle::new(server);
    let row = linked(&state, None, "discord").await;
    let (calls, gateway) = mock_gateway(&mut state, Arc::new(AtomicBool::new(false))).await;
    let _gateway = tokio_util::task::AbortOnDropHandle::new(gateway);
    due(&state, &row.id).await;
    for auth_method in [
        crate::mw::auth::AuthMethod::ApiKey,
        crate::mw::auth::AuthMethod::Delegated,
    ] {
        let mut auth = crate::test_utils::test_auth_user(OWNER);
        auth.auth_method = auth_method;
        assert!(
            gateway_retry::retry_channel(State(state.clone()), auth, Path(row.id.clone()))
                .await
                .is_err()
        );
    }
    assert!(
        gateway_retry::retry_channel(
            State(state.clone()),
            crate::test_utils::test_auth_user(&Uuid::new_v4().to_string()),
            Path(row.id.clone())
        )
        .await
        .is_err()
    );
    assert!(
        matches!(retry_http(&state,&row).await,Err(AppError::Conflict(code)) if code == "flag_changed")
    );
    crate::services::security_readiness_service::ready_test_replica(&state.db).await;
    enable_gateway_for(&state, "discord", OWNER).await;
    state
        .db
        .collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .insert_one(doc! {
        "_id":"answering","user_id":OWNER,"channel":{"nyxbot_channel_id":&row.id},
        "active_turn":{"started_at":bson::DateTime::now()}})
        .await
        .unwrap();
    assert!(
        matches!(retry_http(&state,&row).await,Err(AppError::Conflict(code)) if code == "answering")
    );
    state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .update_one(doc! {"_id":&row.id}, doc! {"$set":{"owner_sender_ids":[]}})
        .await
        .unwrap();
    assert!(
        matches!(retry_http(&state,&row).await,Err(AppError::Conflict(code)) if code == "owner_verification_required")
    );
    assert!(calls.lock().await.is_empty());
    assert!(
        load_channel(&state, OWNER, &row.id)
            .await
            .unwrap()
            .gateway_attempted_at
            .is_none()
    );
}

#[tokio::test]
async fn retry_2183_org_admin_revocation_is_live() {
    let (mut state, _, server) = setup("retry2183_org_revoked").await;
    let _server = tokio_util::task::AbortOnDropHandle::new(server);
    let org = add_org(&state).await;
    let row = linked(&state, Some(&org), "discord").await;
    let (calls, gateway) = mock_gateway(&mut state, Arc::new(AtomicBool::new(false))).await;
    let _gateway = tokio_util::task::AbortOnDropHandle::new(gateway);
    crate::services::security_readiness_service::ready_test_replica(&state.db).await;
    enable_gateway_for(&state, "discord", OWNER).await;
    state
        .db
        .collection::<bson::Document>(MEMBERSHIPS)
        .update_one(
            doc! {"org_user_id":&org,"member_user_id":OWNER},
            doc! {"$set":{"role":"member"}},
        )
        .await
        .unwrap();
    assert!(
        matches!(retry_http(&state,&row).await,Err(AppError::Forbidden(code)) if code == "org_access_lost")
    );
    assert!(calls.lock().await.is_empty());
}

#[tokio::test]
async fn retry_2183_tool_is_nyxbot_only_and_uses_channel_management_confirmation() {
    use crate::services::assistant_acknowledgement_service::{
        OwnerActionClass, known_action_class,
    };
    let f = crate::services::assistant_authority_tests::fixture("retry2183_tool").await;
    let args = json!({"channel_agent_id":Uuid::new_v4().to_string()});
    assert_eq!(
        known_action_class("nyxid__retry_channel_gateway", &args),
        Some(OwnerActionClass::Sensitive)
    );
    let (result, error) = crate::handlers::assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__retry_channel_gateway",
        &args,
    )
    .await;
    assert!(error);
    assert_eq!(result["error"], "orchestrator_only");
    let mut guest = f.chat.clone();
    guest.guest = true;
    let (result, error) = crate::handlers::assistant_team::execute_tool(
        &f.state,
        &guest,
        "nyxid__retry_channel_gateway",
        &args,
    )
    .await;
    assert!(error);
    assert_eq!(
        result["error"],
        crate::services::assistant_acknowledgement_service::guest_refusal()["error"]
    );
}

const INTENT3176: &str = crate::services::nyxbot_gateway_source::DISCORD_MESSAGE_CONTENT_REQUIRED;

async fn unverified3176(state: &AppState, row: &NyxbotChannel) -> NyxbotChannel {
    state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .update_one(
            doc! {"_id":&row.id},
            doc! {"$set":{"owner_sender_ids":[],"gateway_native_activation":INTENT3176}},
        )
        .await
        .unwrap();
    load_channel(state, OWNER, &row.id).await.unwrap()
}

async fn missing3176(server: &MockServer) -> wiremock::MockGuard {
    Mock::given(path("/applications/@me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"100","flags":0})))
        .with_priority(1)
        .mount_as_scoped(server)
        .await
}

async fn intent_switch3176(server: &MockServer) -> Arc<std::sync::atomic::AtomicU64> {
    let flags = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let observed = flags.clone();
    Mock::given(path("/applications/@me"))
        .respond_with(move |_: &wiremock::Request| {
            ResponseTemplate::new(200).set_body_json(
                json!({"id":"100","flags":observed.load(std::sync::atomic::Ordering::SeqCst)}),
            )
        })
        .with_priority(1)
        .mount(server)
        .await;
    flags
}

#[tokio::test]
async fn ac1_ac3_intent_refusal_has_no_gateway_effects_and_human_recovers_unverified() {
    for relay_on in [false, true] {
        let (mut state, _, agent) = setup("ac1_3176_connect").await;
        let _agent = tokio_util::task::AbortOnDropHandle::new(agent);
        let row = linked(&state, None, "discord").await;
        let (identity, _guard) = native_discord_identity(&state, &row).await;
        let intent = intent_switch3176(&identity).await;
        let (calls, gateway) = mock_gateway(&mut state, Arc::new(AtomicBool::new(false))).await;
        let _gateway = tokio_util::task::AbortOnDropHandle::new(gateway);
        enable_gateway_for(&state, "discord", OWNER).await;
        if relay_on {
            crate::services::feature_flag_service::set_platform_override(
                &state.db,
                crate::services::feature_flag_service::DISCORD_GATEWAY_FLAG_KEY,
                &FlagTarget::User(OWNER.into()),
                true,
                OWNER,
            )
            .await
            .unwrap();
        }
        // A fresh connect must persist the refusal before any release/CMA create.
        state
            .db
            .collection::<NyxbotChannel>(CHANNELS)
            .delete_one(doc! {"_id":&row.id})
            .await
            .unwrap();
        state
            .db
            .collection::<bson::Document>(ROUTES)
            .delete_one(doc! {"_id":&row.route_id})
            .await
            .unwrap();
        let nyxbot = crate::services::assistant_team_service::ensure_nyxbot(&state.db, OWNER)
            .await
            .unwrap();
        let (refused, _) = Box::pin(connect(&state, OWNER, None, &row.channel_bot_id, &nyxbot))
            .await
            .unwrap();
        assert_eq!(refused.transport, "direct");
        assert!(refused.owner_sender_ids.is_empty());
        assert_eq!(
            refused.gateway_native_activation.as_deref(),
            Some(INTENT3176)
        );
        assert_eq!(
            state
                .db
                .collection::<bson::Document>(
                    crate::models::nyxbot_gateway_release::COLLECTION_NAME
                )
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        assert!(!calls.lock().await.iter().any(|call| call.0 == "POST"));
        let bot = channel_bot_service::get_bot(&state.db, &row.channel_bot_id)
            .await
            .unwrap();
        let health = serde_json::to_value(
            crate::handlers::channel_bots::health_loaded(&state, &bot, true, true)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(health["discord_intake"]["code"], INTENT3176);
        assert_eq!(health["recommended_action"], "reconnect");
        assert!(
            health["recommended_action_text"]
                .as_str()
                .unwrap()
                .contains("available ten minutes after the last attempt")
        );
        let listing = channel_listing(&state, OWNER, false).await.unwrap();
        assert!(
            listing["channel_agents"][0]["gateway_fallback_reason"]
                .as_str()
                .unwrap()
                .starts_with("Message Content Intent is off")
        );
        assert_eq!(listing["channel_agents"][0]["gateway_retry_allowed"], true);
        assert!(
            matches!(retry_http(&state,&refused).await,Err(AppError::Conflict(code)) if code=="native_gateway_retry_rate_limited")
        );
        due(&state, &refused.id).await;
        assert_eq!(
            retry_http(&state, &refused).await.unwrap().0["code"],
            INTENT3176
        );
        assert!(!calls.lock().await.iter().any(|call| call.0 == "POST"));
        intent.store(1 << 19, std::sync::atomic::Ordering::SeqCst);
        due(&state, &refused.id).await;
        assert_eq!(
            retry_http(&state, &refused).await.unwrap().0["code"],
            "native_gateway_selected"
        );
        let moved = load_channel(&state, OWNER, &refused.id).await.unwrap();
        assert!(moved.owner_sender_ids.is_empty());
        assert_eq!(moved.link_code_hash, refused.link_code_hash);
        assert_eq!(moved.link_code_expires_at, refused.link_code_expires_at);
    }
}

#[tokio::test]
async fn ac3b_i_assistant_cannot_use_unverified_intent_exception() {
    let (state, _, agent) = setup("ac3bi_3176_assistant").await;
    let _agent = tokio_util::task::AbortOnDropHandle::new(agent);
    let row = linked(&state, None, "discord").await;
    let row = unverified3176(&state, &row).await;
    assert!(
        matches!(gateway_retry::retry(&state,OWNER,&row.id,gateway_retry::RetryCaller::Assistant).await,
        Err(AppError::Conflict(code)) if code=="owner_verification_required")
    );
}

#[tokio::test]
async fn ac3b_i_tool_dispatch_refusal_is_error_without_mutation_or_action_receipt() {
    use crate::services::assistant_acknowledgement_service as acks;
    let (mut state, _, agent) = setup("ac3bi_3176_tool_dispatch").await;
    let _agent = tokio_util::task::AbortOnDropHandle::new(agent);
    let row = linked(&state, None, "discord").await;
    let row = unverified3176(&state, &row).await;
    let (calls, gateway) = mock_gateway(&mut state, Arc::new(AtomicBool::new(false))).await;
    let _gateway = tokio_util::task::AbortOnDropHandle::new(gateway);
    crate::services::assistant_settings_service::update(
        &state.db,
        OWNER,
        crate::services::assistant_settings_service::Update {
            access_mode: Some(crate::models::assistant_settings::AccessMode::Autopilot),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let conversation = crate::services::assistant_authority_tests::new_orchestrator(
        &state,
        OWNER,
        "Retry my Discord channel",
    )
    .await;
    let chat = acks::for_key(&state.db, OWNER, Some(&conversation.credential_api_key_id))
        .await
        .unwrap()
        .unwrap();
    let tool = "nyxid__retry_channel_gateway";
    let args = json!({"channel_agent_id":row.id});
    let gate = acks::confirmation_needed(
        &state.db,
        &chat,
        acks::ActionFacts::of(acks::classify_owner_action(tool, &args)),
        false,
    )
    .await
    .unwrap();
    assert!(
        gate.auto_allowed().is_some(),
        "the real dispatch must reach the automatic-action gate"
    );
    let channels = state.db.collection::<bson::Document>(CHANNELS);
    let before = channels
        .find_one(doc! {"_id":&row.id})
        .await
        .unwrap()
        .unwrap();
    let receipts = state
        .db
        .collection::<bson::Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME);
    let receipt_filter = doc! {"conversation_id":&conversation.id,"tool_name":tool,
    "kind":"action","decided_by":"access_mode"};
    assert_eq!(
        receipts
            .count_documents(receipt_filter.clone())
            .await
            .unwrap(),
        0
    );
    let (value, is_error) =
        crate::handlers::assistant_team::execute_tool(&state, &chat, tool, &args).await;
    assert!(is_error, "refused tool execution is an error: {value}");
    assert_eq!(value["error"], "conflict");
    assert_eq!(value["code"], "owner_verification_required");
    assert_eq!(value["message"], "owner_verification_required");
    let instructions = value["instructions"].as_str().unwrap();
    assert!(instructions.contains("Retry native gateway now"));
    assert!(instructions.contains("channel settings"));
    assert!(
        calls.lock().await.is_empty(),
        "refusal must not call the gateway"
    );
    assert_eq!(
        channels
            .find_one(doc! {"_id":&row.id})
            .await
            .unwrap()
            .unwrap(),
        before
    );
    assert_eq!(
        receipts.count_documents(receipt_filter).await.unwrap(),
        0,
        "a refused action must not record an automatic success receipt"
    );
}

#[tokio::test]
async fn ac3b_ii_nonhuman_credentials_rejected_on_intent_refused_row() {
    let (state, _, agent) = setup("ac3bii_3176_guard").await;
    let _agent = tokio_util::task::AbortOnDropHandle::new(agent);
    let row = linked(&state, None, "discord").await;
    let row = unverified3176(&state, &row).await;
    for method in [
        crate::mw::auth::AuthMethod::ApiKey,
        crate::mw::auth::AuthMethod::Delegated,
        crate::mw::auth::AuthMethod::ServiceAccount,
        crate::mw::auth::AuthMethod::Relay,
    ] {
        let mut auth = crate::test_utils::test_auth_user(OWNER);
        auth.auth_method = method;
        let error = gateway_retry::retry_channel(State(state.clone()), auth, Path(row.id.clone()))
            .await
            .unwrap_err();
        assert_eq!(error.status_code(), StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn ac3b_iii_nonowner_and_revoked_org_admin_cannot_retry() {
    let (state, _, agent) = setup("ac3biii_3176_authority").await;
    let _agent = tokio_util::task::AbortOnDropHandle::new(agent);
    let row = linked(&state, None, "discord").await;
    let row = unverified3176(&state, &row).await;
    assert!(matches!(
        gateway_retry::retry_channel(
            State(state.clone()),
            crate::test_utils::test_auth_user(&Uuid::new_v4().to_string()),
            Path(row.id)
        )
        .await,
        Err(AppError::NotFound(_))
    ));
    let org = add_org(&state).await;
    let row = linked(&state, Some(&org), "discord").await;
    let row = unverified3176(&state, &row).await;
    state
        .db
        .collection::<bson::Document>(MEMBERSHIPS)
        .update_one(
            doc! {"org_user_id":&org,"member_user_id":OWNER},
            doc! {"$set":{"role":"member"}},
        )
        .await
        .unwrap();
    assert!(matches!(
        retry_http(&state, &row).await,
        Err(AppError::Forbidden(_))
    ));
}

#[tokio::test]
async fn ac3b_iv_other_activation_codes_do_not_skip_verification() {
    let (state, _, agent) = setup("ac3biv_3176_codes").await;
    let _agent = tokio_util::task::AbortOnDropHandle::new(agent);
    let row = linked(&state, None, "discord").await;
    unverified3176(&state, &row).await;
    for code in [
        Some("gateway_native_unavailable"),
        Some("gateway_native_draining"),
        None,
    ] {
        state
            .db
            .collection::<NyxbotChannel>(CHANNELS)
            .update_one(
                doc! {"_id":&row.id},
                doc! {"$set":{"gateway_native_activation":code}},
            )
            .await
            .unwrap();
        assert!(
            matches!(retry_http(&state,&row).await,Err(AppError::Conflict(code)) if code=="owner_verification_required")
        );
    }
}

#[tokio::test]
async fn ac3b_vi_unverified_retry_cas_and_spacing() {
    let (mut state, _, agent) = setup("ac3bvi_3176_cas").await;
    let _agent = tokio_util::task::AbortOnDropHandle::new(agent);
    let row = linked(&state, None, "discord").await;
    let row = unverified3176(&state, &row).await;
    let (identity, _guard) = native_discord_identity(&state, &row).await;
    let _missing = missing3176(&identity).await;
    let (calls, gateway) = mock_gateway(&mut state, Arc::new(AtomicBool::new(false))).await;
    let _gateway = tokio_util::task::AbortOnDropHandle::new(gateway);
    enable_gateway_for(&state, "discord", OWNER).await;
    due(&state, &row.id).await;
    let (first, second) = tokio::join!(retry_http(&state, &row), retry_http(&state, &row));
    let (success, error) = if first.is_ok() {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(success.unwrap().0["code"], INTENT3176);
    assert!(matches!(error,Err(AppError::Conflict(code)) if code=="native_gateway_retry_busy"));
    assert!(
        matches!(retry_http(&state,&row).await,Err(AppError::Conflict(code)) if code=="native_gateway_retry_rate_limited")
    );
    let data = audit_data(&state, "nyxbot_channel_native_gateway_retried", &row.id).await;
    assert_eq!(data["owner_unverified_exception"], true);
    assert_eq!(data["trigger"], "owner");
    let serialized = data.to_string();
    for private in ["test-discord-token", "flags", "private message"] {
        assert!(!serialized.contains(private));
    }
    assert!(!calls.lock().await.iter().any(|call| call.0 == "POST"));
}

#[tokio::test]
async fn ac3c_ac3b_viii_sweep_excludes_other_codes_platforms_status_and_transport() {
    for (field, value) in [
        ("gateway_native_activation", "gateway_native_unavailable"),
        ("gateway_native_activation", "gateway_native_draining"),
        ("platform", "lark"),
        ("status", "pending"),
        ("transport", "gateway"),
    ] {
        let (mut state, _, agent) = setup("ac3c_3176_negative").await;
        let _agent = tokio_util::task::AbortOnDropHandle::new(agent);
        let row = linked(&state, None, "discord").await;
        unverified3176(&state, &row).await;
        let (calls, gateway) = mock_gateway(&mut state, Arc::new(AtomicBool::new(false))).await;
        let _gateway = tokio_util::task::AbortOnDropHandle::new(gateway);
        enable_gateway_for(&state, "discord", OWNER).await;
        state
            .db
            .collection::<NyxbotChannel>(CHANNELS)
            .update_one(doc! {"_id":&row.id}, doc! {"$set":{field:value}})
            .await
            .unwrap();
        due(&state, &row.id).await;
        switch_to_gateway(&state).await.unwrap();
        let saved = load_channel(&state, OWNER, &row.id).await.unwrap();
        assert!(saved.gateway_attempted_at.is_none(), "{field}={value}");
        assert!(saved.owner_sender_ids.is_empty());
        assert_eq!(saved.link_code_hash, row.link_code_hash);
        assert!(!calls.lock().await.iter().any(|call| call.0 == "POST"));
        assert_eq!(state.db.collection::<AuditLog>(AUDIT).count_documents(doc!{"event_type":"nyxbot_channel_transport_checked","event_data.owner_unverified_exception":true}).await.unwrap(),0);
    }
}

#[tokio::test]
async fn ac3c_sweep_missing_intent_has_no_effect_and_fixed_intent_moves_once() {
    let (mut state, _, agent) = setup("ac3c_3176_recovery").await;
    let _agent = tokio_util::task::AbortOnDropHandle::new(agent);
    let row = linked(&state, None, "discord").await;
    let row = unverified3176(&state, &row).await;
    let (identity, _guard) = native_discord_identity(&state, &row).await;
    let intent = intent_switch3176(&identity).await;
    let (calls, gateway) = mock_gateway(&mut state, Arc::new(AtomicBool::new(false))).await;
    let _gateway = tokio_util::task::AbortOnDropHandle::new(gateway);
    enable_gateway_for(&state, "discord", OWNER).await;
    state.db.collection::<NyxbotChannel>(CHANNELS).update_one(doc!{"_id":&row.id},doc!{"$set":{"gateway_native_activation_detail":"old.detail","gateway_native_activation_operation":"create"}}).await.unwrap();
    due(&state, &row.id).await;
    let keys = state
        .db
        .collection::<bson::Document>(crate::models::api_key::COLLECTION_NAME);
    let before = keys.count_documents(doc! {}).await.unwrap();
    switch_to_gateway(&state).await.unwrap();
    let saved = load_channel(&state, OWNER, &row.id).await.unwrap();
    assert_eq!(saved.gateway_native_activation.as_deref(), Some(INTENT3176));
    assert!(saved.gateway_native_activation_detail.is_none());
    assert!(saved.gateway_native_activation_operation.is_none());
    assert!(saved.owner_sender_ids.is_empty());
    assert_eq!(saved.link_code_hash, row.link_code_hash);
    assert_eq!(saved.link_code_expires_at, row.link_code_expires_at);
    assert_eq!(keys.count_documents(doc! {}).await.unwrap(), before);
    assert_eq!(
        state
            .db
            .collection::<bson::Document>(crate::models::nyxbot_gateway_release::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert!(!calls.lock().await.iter().any(|call| call.0 == "POST"));
    let audit = audit_data(&state, "nyxbot_channel_transport_checked", &row.id).await;
    assert_eq!(audit["trigger"], "sweep");
    assert_eq!(audit["owner_unverified_exception"], true);
    // The 23-hour timestamp claim remains authoritative.
    intent.store(1 << 19, std::sync::atomic::Ordering::SeqCst);
    switch_to_gateway(&state).await.unwrap();
    assert_eq!(
        load_channel(&state, OWNER, &row.id)
            .await
            .unwrap()
            .transport,
        "direct"
    );
    due(&state, &row.id).await;
    switch_to_gateway(&state).await.unwrap();
    let moved = load_channel(&state, OWNER, &row.id).await.unwrap();
    assert_eq!(moved.transport, "gateway");
    assert!(moved.owner_sender_ids.is_empty());
    assert_eq!(moved.link_code_hash, row.link_code_hash);
    assert_eq!(
        calls
            .lock()
            .await
            .iter()
            .filter(|call| call.0 == "POST")
            .count(),
        1
    );
}

#[tokio::test]
async fn ac3c_unverified_sweep_release_fence_cannot_be_bypassed() {
    let (mut state, _, agent) = setup("ac3c_3176_release_fence").await;
    let _agent = tokio_util::task::AbortOnDropHandle::new(agent);
    let row = linked(&state, None, "discord").await;
    let row = unverified3176(&state, &row).await;
    let (_identity, _guard) = native_discord_identity(&state, &row).await;
    let (calls, gateway) = mock_gateway(&mut state, Arc::new(AtomicBool::new(false))).await;
    let _gateway = tokio_util::task::AbortOnDropHandle::new(gateway);
    enable_gateway_for(&state, "discord", OWNER).await;
    state.db.collection::<bson::Document>(crate::models::nyxbot_gateway_release::COLLECTION_NAME)
        .insert_one(doc!{"_id":"retained3176","channel_bot_id":&row.channel_bot_id,"state":"review_required","last_error":"release_unconfirmed"}).await.unwrap();
    due(&state, &row.id).await;
    switch_to_gateway(&state).await.unwrap();
    let saved = load_channel(&state, OWNER, &row.id).await.unwrap();
    assert_eq!(saved.transport, "direct");
    assert!(saved.owner_sender_ids.is_empty());
    assert_eq!(saved.link_code_hash, row.link_code_hash);
    assert!(!calls.lock().await.iter().any(|call| call.0 == "POST"));
    let audit = audit_data(&state, "nyxbot_channel_transport_checked", &row.id).await;
    assert_eq!(audit["owner_unverified_exception"], false);
    assert_eq!(audit["error_code"], "gateway_native_draining");
}

async fn register3176(
    state: &AppState,
    server: &MockServer,
    hosted: bool,
) -> crate::handlers::channel_bots::CreateChannelBotResponse {
    use crate::services::channel_connect_link_service as links;
    let adapter =
        crate::services::channel_adapters::discord::DiscordAdapter::with_fixture_url(server.uri());
    let body=serde_json::from_value(json!({"platform":"discord","bot_token":"test-discord-token","public_key":"a".repeat(64),"label":"Hosted intent test"})).unwrap();
    let created = if hosted {
        Some(
            links::create(
                &state.db,
                &state.encryption_keys,
                links::CreateInput {
                    actor: OWNER.into(),
                    owner: OWNER.into(),
                    platform: "discord".into(),
                    label: "Hosted intent test".into(),
                    requested_by: None,
                    app_id: None,
                    callback_url: None,
                    webhook_url: None,
                    expires_in: None,
                },
            )
            .await
            .unwrap(),
        )
    } else {
        None
    };
    let claim = if let Some(created) = &created {
        Some(
            links::claim(&state.db, OWNER, &created.token, "manual")
                .await
                .unwrap(),
        )
    } else {
        None
    };
    let (_, response) = crate::handlers::channel_bots::create_bot_with_link(
        state,
        crate::test_utils::test_auth_user(OWNER),
        crate::telemetry::TelemetryContext::default(),
        body,
        &adapter,
        &crate::services::telegram_new_api::TelegramApi::new(&state.http_client),
        claim.as_ref(),
    )
    .await
    .unwrap();
    if let Some(created) = created {
        assert_eq!(
            links::get(&state.db, &created.link.id)
                .await
                .unwrap()
                .bot_id
                .as_deref(),
            Some(response.0.id.as_str())
        );
    }
    response.0
}

#[tokio::test]
async fn ac9_both_registration_paths_return_enabled_missing_unknown_without_refusing() {
    for hosted in [false, true] {
        for (app, state_name) in [
            (json!({"id":"100","flags":1<<19}), "enabled"),
            (json!({"id":"100","flags":0}), "missing"),
            (json!({"id":"100"}), "unknown"),
        ] {
            let (state, _, agent) = setup("ac9_3176_registration").await;
            let _agent = tokio_util::task::AbortOnDropHandle::new(agent);
            let discord = MockServer::start().await;
            Mock::given(path("/users/@me"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({"id":"100","username":"fixturebot","bot":true})),
                )
                .mount(&discord)
                .await;
            Mock::given(path("/applications/@me"))
                .respond_with(ResponseTemplate::new(200).set_body_json(app))
                .expect(1)
                .mount(&discord)
                .await;
            let response = register3176(&state, &discord, hosted).await;
            let value = serde_json::to_value(&response).unwrap();
            assert_eq!(
                value["setup_checks"],
                json!([{"code":"discord_message_content_intent","state":state_name}])
            );
            assert_eq!(
                value["status"], "active",
                "registration preserves its existing response status"
            );
            assert_eq!(
                channel_bot_service::get_bot(&state.db, &response.id)
                    .await
                    .unwrap()
                    .status,
                "pending_webhook"
            );
            assert!(!value["setup_checks"].to_string().contains("flags"));
        }
    }
}

#[tokio::test]
async fn ac10_ac3b_v_hosted_bot_promotes_only_on_native_admission_and_owner_link_code() {
    let (mut state, _, agent) = setup("ac10_3176_hosted_admission").await;
    let _agent = tokio_util::task::AbortOnDropHandle::new(agent);
    let discord = MockServer::start().await;
    Mock::given(path("/users/@me"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"id":"100","username":"fixturebot","bot":true})),
        )
        .mount(&discord)
        .await;
    native_tests::message_content_enabled(&discord).await;
    let intent = intent_switch3176(&discord).await;
    let bot = register3176(&state, &discord, true).await;
    crate::services::nyxbot_gateway_source::TEST_DISCORD_BASES
        .lock()
        .unwrap()
        .insert(bot.id.clone(), discord.uri());
    let _guard = native_tests::NativeDiscordFixtureGuard(bot.id.clone());
    let (_, gateway) = mock_gateway(&mut state, Arc::new(AtomicBool::new(false))).await;
    let _gateway = tokio_util::task::AbortOnDropHandle::new(gateway);
    crate::services::security_readiness_service::ready_test_replica(&state.db).await;
    enable_gateway_for(&state, "discord", OWNER).await;
    let nyxbot = crate::services::assistant_team_service::ensure_nyxbot(&state.db, OWNER)
        .await
        .unwrap();
    let (row, link) = Box::pin(connect(&state, OWNER, None, &bot.id, &nyxbot))
        .await
        .unwrap();
    assert_eq!(row.transport, "direct");
    assert!(row.owner_sender_ids.is_empty());
    let hash = row.link_code_hash.clone();
    let expires = row.link_code_expires_at;
    intent.store(1 << 19, std::sync::atomic::Ordering::SeqCst);
    due(&state, &row.id).await;
    assert_eq!(
        retry_http(&state, &row).await.unwrap().0["code"],
        "native_gateway_selected"
    );
    let moved = load_channel(&state, OWNER, &row.id).await.unwrap();
    assert!(moved.owner_sender_ids.is_empty());
    assert_eq!(moved.link_code_hash, hash);
    assert_eq!(moved.link_code_expires_at, expires);
    let key = decrypt_agent_key(&state, &moved).await.unwrap().unwrap();
    let ensured = put_conversation(
        State(state.clone()),
        Path((moved.binding_id.clone().unwrap(), PARTITION.into())),
        bearer(&key),
    )
    .await;
    assert_eq!(ensured.status(), StatusCode::OK);
    let mut stranger = native_tests::native_event(&moved, "6001", "hello");
    stranger["metadata"]["cmaeg.actor"] = json!("42");
    stranger["event_context"]["activity"]["actor"]["id"] = json!("42");
    let guest = body_text(respond(&state, &key, &stranger, "ac3bv_guest").await).await;
    assert!(!guest.contains("linked your account"));
    assert!(
        load_channel(&state, OWNER, &row.id)
            .await
            .unwrap()
            .owner_sender_ids
            .is_empty()
    );
    let owner = native_tests::native_event(&moved, "6002", &link.code);
    let response = respond(&state, &key, &owner, "ac10_owner_link").await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = body_text(response).await;
    let current = load_channel(&state, OWNER, &row.id).await.unwrap();
    assert_eq!(current.owner_sender_ids, vec!["7"]);
    let bot = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    assert_eq!(bot.status, "active");
    assert!(bot.diagnostics.last_inbound_at.is_some());
    assert_eq!(
        bot.diagnostics.last_inbound_source.as_deref(),
        Some("native_discord_gateway")
    );
}

#[tokio::test]
async fn ac11_disconnect_settled_drain_relink_uses_fresh_record() {
    let (mut state, _, agent) = setup("ac11_3176_relink").await;
    let _agent = tokio_util::task::AbortOnDropHandle::new(agent);
    let row = linked(&state, None, "discord").await;
    let (_identity, _guard) = native_discord_identity(&state, &row).await;
    let (_, gateway) = mock_gateway(&mut state, Arc::new(AtomicBool::new(false))).await;
    let _gateway = tokio_util::task::AbortOnDropHandle::new(gateway);
    enable_gateway_for(&state, "discord", OWNER).await;
    due(&state, &row.id).await;
    assert_eq!(
        retry_http(&state, &row).await.unwrap().0["code"],
        "native_gateway_selected"
    );
    let native = load_channel(&state, OWNER, &row.id).await.unwrap();
    Box::pin(disconnect(&state, OWNER, &native.id))
        .await
        .unwrap();
    let nyxbot = crate::services::assistant_team_service::ensure_nyxbot(&state.db, OWNER)
        .await
        .unwrap();
    let (early, _) = Box::pin(connect(&state, OWNER, None, &row.channel_bot_id, &nyxbot))
        .await
        .unwrap();
    assert_eq!(early.transport, "direct");
    assert_eq!(
        early.gateway_native_activation.as_deref(),
        Some("gateway_native_draining")
    );
    Box::pin(disconnect(&state, OWNER, &early.id))
        .await
        .unwrap();
    complete_native_drain(&state, &native).await;
    let (relinked, _) = Box::pin(connect(&state, OWNER, None, &row.channel_bot_id, &nyxbot))
        .await
        .unwrap();
    assert_eq!(relinked.transport, "gateway");
    assert_ne!(relinked.gateway_record_id, native.gateway_record_id);
}

#[tokio::test]
async fn ac7_new_intake_codes_do_not_overwrite_delivery_results() {
    for direct in [false, true] {
        let (state, _, agent) = setup("ac7_3176_delivery").await;
        let _agent = tokio_util::task::AbortOnDropHandle::new(agent);
        let row = if direct {
            let row = linked(&state, None, "discord").await;
            unverified3176(&state, &row).await
        } else {
            native_tests::native_channel(&state).await.0
        };
        let gateway = MockServer::start().await;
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
        let body = json!({"native_discord_activation":{"state":"selected","connection":{
            "scope":"serving_instance","outcome":"blocked","lease":"released","stale":false,"observed_at":Utc::now().to_rfc3339(),
            "retry_at":null,"connected":false,"authenticated":false,"ready":false,"last_failure_code":"disallowed_intents"}}});
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&gateway)
            .await;
        for error in [None, Some("not_received")] {
            state.db.collection::<NyxbotChannel>(CHANNELS).update_one(doc!{"_id":&row.id},doc!{"$set":{"delivery_status":"failing","delivery_error":error,"delivery_checked_at":null}}).await.unwrap();
            crate::handlers::nyxbot::status::check_deliveries(&state)
                .await
                .unwrap();
            let current = load_channel(&state, OWNER, &row.id).await.unwrap();
            assert_eq!(current.delivery_status.as_deref(), Some("failing"));
            assert_eq!(current.delivery_error.as_deref(), error);
        }
    }
}

#[tokio::test]
async fn ac3b_vii_exception_audit_is_owner_metadata_only() {
    let (mut state, _, agent) = setup("ac3bvii_3176_audit").await;
    let _agent = tokio_util::task::AbortOnDropHandle::new(agent);
    let row = linked(&state, None, "discord").await;
    let row = unverified3176(&state, &row).await;
    let (identity, _guard) = native_discord_identity(&state, &row).await;
    let _missing = missing3176(&identity).await;
    let (_, gateway) = mock_gateway(&mut state, Arc::new(AtomicBool::new(false))).await;
    let _gateway = tokio_util::task::AbortOnDropHandle::new(gateway);
    enable_gateway_for(&state, "discord", OWNER).await;
    due(&state, &row.id).await;
    assert_eq!(
        retry_http(&state, &row).await.unwrap().0["code"],
        INTENT3176
    );
    let audit = audit_data(&state, "nyxbot_channel_native_gateway_retried", &row.id).await;
    assert_eq!(audit["owner_unverified_exception"], true);
    assert_eq!(audit["trigger"], "owner");
    for private in ["test-discord-token", "flags", "private message"] {
        assert!(!audit.to_string().contains(private));
    }
}
