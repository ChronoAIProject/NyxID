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

#[tokio::test]
async fn retry_3176_allows_unverified_personal_and_org_specialist_bots_while_keeping_fences() {
    use crate::services::feature_flag_service::{FlagTarget, set_platform_override};

    // Case 1: personal Discord bot with empty owner_sender_ids after Message Content fallback.
    let (mut state, _, server) = setup("retry3176_personal_unverified").await;
    let _server = tokio_util::task::AbortOnDropHandle::new(server);
    let row = linked(&state, None, "discord").await;
    let (_identity, _guard) = native_discord_identity(&state, &row).await;
    let (calls, gateway) = mock_gateway(&mut state, Arc::new(AtomicBool::new(false))).await;
    let _gateway = tokio_util::task::AbortOnDropHandle::new(gateway);
    enable_gateway_for(&state, "discord", OWNER).await;
    state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .update_one(
            doc! {"_id": &row.id},
            doc! {
                "$set": {
                    "owner_sender_ids": [],
                    "gateway_native_activation": crate::services::nyxbot_gateway_source::MESSAGE_CONTENT_REQUIRED,
                },
                "$unset": {"gateway_attempted_at": ""},
            },
        )
        .await
        .unwrap();

    // Non-human credentials and foreign humans remain refused.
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
            Path(row.id.clone()),
        )
        .await
        .is_err()
    );

    // An active native drain guard still fences retry without calling the gateway.
    state
        .db
        .collection::<bson::Document>(crate::models::nyxbot_gateway_release::COLLECTION_NAME)
        .insert_one(doc! {
            "_id": "drain-guard",
            "channel_id": "prior-channel",
            "channel_bot_id": &row.channel_bot_id,
            "state": "review_required",
            "native_drain_for": "prior-release",
            "native_not_before": bson::DateTime::from_chrono(Utc::now() + ChronoDuration::seconds(90)),
        })
        .await
        .unwrap();
    let drained = retry_http(&state, &row).await.unwrap().0;
    assert_eq!(drained["moved_to_gateway"], false);
    assert_eq!(drained["code"], "gateway_native_draining");
    assert!(calls.lock().await.is_empty());

    // Once the drain clears, the unverified human owner can retry onto native Discord without
    // gaining any sender verification authority.
    state
        .db
        .collection::<bson::Document>(crate::models::nyxbot_gateway_release::COLLECTION_NAME)
        .delete_one(doc! {"_id": "drain-guard"})
        .await
        .unwrap();
    due(&state, &row.id).await;
    let retried = retry_http(&state, &row).await.unwrap().0;
    assert_eq!(retried["moved_to_gateway"], true);
    assert_eq!(retried["channel_agent"]["transport"], "gateway");
    assert_eq!(retried["channel_agent"]["owner_linked"], false);
    let moved = load_channel(&state, OWNER, &row.id).await.unwrap();
    assert_eq!(moved.transport, "gateway");
    assert!(moved.owner_sender_ids.is_empty());
    assert!(matches!(
        moved.gateway_source,
        Some(crate::models::nyxbot_channel::GatewaySource::Discord { .. })
    ));

    // Case 2: org-specialist Discord binding (owner_sender_ids is always empty).
    let (mut state, _, server) = setup("retry3176_org_specialist").await;
    let _server = tokio_util::task::AbortOnDropHandle::new(server);
    let org = add_org(&state).await;
    let other_admin = Uuid::new_v4().to_string();
    let org_member = Uuid::new_v4().to_string();
    for (person, role) in [
        (&other_admin, OrgRole::Admin),
        (&org_member, OrgRole::Member),
    ] {
        state
            .db
            .collection(USERS)
            .insert_one(test_user(person, UserType::Person))
            .await
            .unwrap();
        state
            .db
            .collection::<OrgMembership>(MEMBERSHIPS)
            .insert_one(crate::test_utils::test_membership(&org, person, role, None))
            .await
            .unwrap();
    }
    crate::services::security_readiness_service::ready_test_replica(&state.db).await;
    for flag in [
        crate::services::org_channel_service::FLAG,
        "assistant:org-agents",
        crate::services::feature_flag_service::NYXAGENT_ENGINE_FLAG_KEY,
    ] {
        set_platform_override(&state.db, flag, &FlagTarget::Global, true, OWNER)
            .await
            .unwrap();
    }
    let (specialist, _) = crate::services::assistant_team_service::create_specialist_for(
        &state.db,
        &state.encryption_keys,
        OWNER,
        &org,
        crate::services::assistant_team_service::CreateRequest {
            name: "discord-org-specialist".into(),
            description: "Org specialist".into(),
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
    let mut bot = bot_doc("discord", "Org Discord");
    bot.insert("user_id", &org);
    let bot_id = bot.get_str("_id").unwrap().to_owned();
    state
        .db
        .collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
        .insert_one(bot)
        .await
        .unwrap();
    let (row, _) = Box::pin(connect(&state, OWNER, None, &bot_id, &specialist))
        .await
        .unwrap();
    assert_eq!(row.transport, "direct");
    assert!(row.org_specialist.is_some());
    assert!(row.owner_sender_ids.is_empty());

    let (_identity, _guard) = native_discord_identity(&state, &row).await;
    let (_, gateway) = mock_gateway(&mut state, Arc::new(AtomicBool::new(false))).await;
    let _gateway = tokio_util::task::AbortOnDropHandle::new(gateway);
    enable_gateway_for(&state, "discord", OWNER).await;
    due(&state, &row.id).await;

    // Regular org member is refused.
    assert!(
        gateway_retry::retry_channel(
            State(state.clone()),
            crate::test_utils::test_auth_user(&org_member),
            Path(row.id.clone()),
        )
        .await
        .is_err()
    );
    // Another live org admin can retry the org-specialist binding onto native Discord.
    let retried = Box::pin(gateway_retry::retry_channel(
        State(state.clone()),
        crate::test_utils::test_auth_user(&other_admin),
        Path(row.id.clone()),
    ))
    .await
    .unwrap()
    .0;
    assert_eq!(retried["moved_to_gateway"], true);
    assert_eq!(retried["channel_agent"]["transport"], "gateway");
    let moved = load_channel(&state, OWNER, &row.id).await.unwrap();
    assert_eq!(moved.transport, "gateway");
    assert!(moved.owner_sender_ids.is_empty());
}

#[tokio::test]
async fn retry_3176_sweep_retries_unverified_discord_bots_without_moving_unverified_lark() {
    let (mut state, _, server) = setup("retry3176_sweep_unverified").await;
    let _server = tokio_util::task::AbortOnDropHandle::new(server);
    let discord_row = linked(&state, None, "discord").await;
    let lark_row = linked(&state, None, "lark").await;
    let (_identity, _guard) = native_discord_identity(&state, &discord_row).await;
    let (_, gateway) = mock_gateway(&mut state, Arc::new(AtomicBool::new(false))).await;
    let _gateway = tokio_util::task::AbortOnDropHandle::new(gateway);
    enable_gateway_for(&state, "discord", OWNER).await;
    enable_gateway_for(&state, "lark", OWNER).await;

    for id in [&discord_row.id, &lark_row.id] {
        state
            .db
            .collection::<NyxbotChannel>(CHANNELS)
            .update_one(
                doc! {"_id": id},
                doc! {
                    "$set": {"owner_sender_ids": []},
                    "$unset": {"gateway_attempted_at": ""},
                },
            )
            .await
            .unwrap();
    }

    switch_to_gateway(&state).await.unwrap();
    let discord_after = load_channel(&state, OWNER, &discord_row.id).await.unwrap();
    assert_eq!(discord_after.transport, "gateway");
    assert!(discord_after.owner_sender_ids.is_empty());

    // Non-Discord unverified bots remain untouched by the sweep.
    switch_to_gateway(&state).await.unwrap();
    let lark_after = load_channel(&state, OWNER, &lark_row.id).await.unwrap();
    assert_eq!(lark_after.transport, "direct");
    assert!(lark_after.gateway_attempted_at.is_none());
}
