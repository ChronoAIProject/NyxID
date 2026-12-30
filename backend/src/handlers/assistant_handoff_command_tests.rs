use super::*;
use crate::services::{
    assistant_nyxagent_runtime as runtime, feature_flag_service as flags,
    security_readiness_service as readiness,
};
use mongodb::event::{EventHandler, command::CommandEvent};

// Buffered frames let command measurements hold periodic timers without also
// holding the mock response's zero-duration Tokio sleep.
async fn setup_cost() -> (AppState, Captures, tokio::task::JoinHandle<()>) {
    let db = connect_transaction_test_database("handoff_cost").await;
    engine::ensure_indexes(&db).await.unwrap();
    db.collection(USERS)
        .insert_one(test_user(OWNER, UserType::Person))
        .await
        .unwrap();
    let state = test_app_state(db);
    let calls: Captures = Arc::new(Mutex::new(vec![]));
    let sink = calls.clone();
    let upstream = Router::new().route(
        "/v1/responses",
        post(move |uri: Uri, headers: HeaderMap, Json(body): Json<Value>| {
            let sink = sink.clone();
            async move {
                sink.lock().await.push(Capture {
                    peer: None,
                    uri, headers, body, received_at: std::time::Instant::now(),
                });
                let delta = json!({"type":"response.output_text.delta","sequence_number":0,"delta":"Partial answer"});
                let completed = json!({"type":"response.completed","sequence_number":1,
                    "response":{"id":RESPONSE,"conversation":{"id":SESSION},"status":"completed",
                    "output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Partial answer completed"}]}]}});
                ([("content-type", "text/event-stream")], format!("data: {delta}\n\ndata: {completed}\n\n"))
            }
        }),
    );
    let server = register_upstream(&state, upstream).await;
    (state, calls, server)
}

async fn check_cost(enabled: bool, fleet_ready: bool) {
    let (original, calls, server) = setup_cost().await;
    let commands = Arc::new(AtomicUsize::new(0));
    let stop_polls = Arc::new(AtomicUsize::new(0));
    let by_command = Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::<
        String,
        usize,
    >::new()));
    let observed = commands.clone();
    let observed_polls = stop_polls.clone();
    let observed_commands = by_command.clone();
    let monitor = crate::test_utils::connect_transaction_test_database_with_command_handler(
        "handoff_commands",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event {
                if event.command.get_str("comment") == Ok("stop_poll") {
                    observed_polls.fetch_add(1, Ordering::SeqCst);
                } else {
                    observed.fetch_add(1, Ordering::SeqCst);
                    let collection = event.command.get_str(&event.command_name).unwrap_or("");
                    *observed_commands
                        .lock()
                        .unwrap()
                        .entry(format!("{}:{collection}", event.command_name))
                        .or_default() += 1;
                }
            }
        }),
    )
    .await;
    let state = test_app_state(monitor.client().database(original.db.name()));
    readiness::observe_test_handoff_readiness(&state.db, true).await;
    if enabled {
        flags::set_platform_override(
            &state.db,
            flags::TURN_HANDOFF_FLAG_KEY,
            &flags::FlagTarget::User(OWNER.into()),
            true,
            OWNER,
        )
        .await
        .unwrap();
    }
    if enabled && fleet_ready {
        runtime::fetch_capabilities(&state, runtime::CapabilityLookup::CurrentCatalog, OWNER, |_| async {
            Ok(Json(json!({"reattach":{"protocol":"nyxagent-reattach-v1","credential_watch":{"interval_seconds":30,"model_request_max_age_seconds":15},"recent_events":32,"max_events":64,"max_event_bytes":65536,"retention_seconds":3600,"max_subscribers_per_response":8,"max_subscribers_per_owner":32}})).into_response())
        }).await.unwrap();
        MODELS.lock().await.insert(
            format!("{}:{OWNER}", state.db.name()),
            (
                Instant::now(),
                Some(vec![ModelInfo::from(
                    model_response(
                        &json!({"id":engine::DEFAULT_MODEL,"inference_credential":"thread"}),
                    )
                    .unwrap(),
                )]),
            ),
        );
    }
    if !fleet_ready {
        readiness::observe_test_handoff_readiness(&state.db, false).await;
    }
    commands.store(0, Ordering::SeqCst);
    by_command.lock().unwrap().clear();
    let (stream_commands, stream_by_command) = crate::test_utils::with_manual_clock(async {
        let response = turns(
            State(state.clone()),
            test_auth_user(OWNER),
            turn_request(None),
        )
        .await
        .unwrap();
        assert!(drain(response).await.contains("turn.completed"));
        state.shutdown.idle().await;
        assert!(stop_polls.load(Ordering::SeqCst) <= 1);
        (
            commands.load(Ordering::SeqCst),
            by_command.lock().unwrap().clone(),
        )
    })
    .await;
    let captured = calls.lock().await;
    assert_eq!(captured.len(), 1);
    assert_eq!(
        captured[0].body["background"] == true,
        enabled && fleet_ready
    );
    crate::services::assistant_everyday::assert_guided_input(&captured[0].body, "hello");
    drop(captured);
    let saved = settled(&state).await;
    let mut input = engine::parse_turn(br#"{"text":"second"}"#).unwrap();
    input.conversation_id = Some(saved.id);
    let ordinary = engine::begin_turn(&state.db, OWNER, &input, &state.encryption_keys)
        .await
        .unwrap();
    let active = ordinary.active_turn.unwrap();
    assert!(active.restart_admission.is_none());
    assert_eq!(
        active.restart_eligibility.as_deref(),
        (enabled && fleet_ready).then_some("discovery_skipped")
    );
    commands.store(0, Ordering::SeqCst);
    assert_eq!(
        stop(
            State(state.clone()),
            test_auth_user(OWNER),
            Path(ordinary.id)
        )
        .await
        .unwrap(),
        StatusCode::NO_CONTENT
    );
    let stop_commands = commands.load(Ordering::SeqCst);
    server.abort();
    let _ = server.await;
    state.db.drop().await.unwrap();
    monitor.drop().await.unwrap();
    // Provisioning the conversation's Agent Key inserts it through the personal
    // erasure fence (find + upsert on personal_owner_write_fences, then a
    // service_accounts lookup), added with #2859.
    // Live identity caches use real elapsed I/O time. Account for those reads
    // separately even while the periodic Tokio timers are held. The old fixed
    // budget minus its ten identity reads is 119; callback finalization adds
    // one conversation-owner read and one transaction commit, giving 121.
    // Reusing prompt guidance flags (#4196) removes two definition reads
    // and three override reads from that non-identity budget.
    let identity_reads: usize = [
        "find:users",
        "find:org_memberships",
        "find:provider_configs",
    ]
    .iter()
    .map(|command| stream_by_command.get(*command).copied().unwrap_or_default())
    .sum();
    // Marker-free turns reuse the personal snapshot. Pin the existing flag
    // commands so a separate Guild lookup cannot hide in the timing margin.
    assert_eq!(
        stream_by_command.get("find:feature_flag_definitions"),
        Some(&1)
    );
    assert_eq!(
        stream_by_command.get("find:feature_flag_overrides"),
        Some(&2)
    );
    assert_eq!(
        stream_by_command.get("aggregate:feature_flag_overrides"),
        Some(&1)
    );
    assert!(
        !stream_by_command
            .keys()
            .any(|command| command.contains(":guild_"))
    );
    eprintln!("ordinary stream {stream_commands}, identity {identity_reads}, stop {stop_commands}");
    assert!(
        stream_commands - identity_reads <= 116,
        "foreground commands: {stream_commands}; identity reads: {identity_reads}; by command: {stream_by_command:?}; periodic Stop reads: {}",
        stop_polls.load(Ordering::SeqCst),
    );
    assert_eq!(stop_commands, 17);
}

#[tokio::test]
async fn handoff_disabled_ordinary_turn_command_counts() {
    check_cost(false, true).await;
}

#[tokio::test]
async fn handoff_enabled_ordinary_turn_command_counts() {
    check_cost(true, true).await;
}

#[tokio::test]
async fn handoff_mixed_fleet_ordinary_turn_command_counts() {
    check_cost(true, false).await;
}

#[tokio::test]
async fn model_listing_waits_for_a_contended_cache_entry() {
    let (state, calls, server) = setup(None, Duration::from_millis(5)).await;
    let auth = test_auth_user(OWNER);
    let mut cache = MODELS.lock().await;
    let listing = live_models(&state, &auth, None);
    tokio::pin!(listing);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut listing)
            .await
            .is_err()
    );
    let profile = model_response(&json!({"id":"nyxagent/test-cached-profile"})).unwrap();
    cache.insert(
        format!("{}:{OWNER}", state.db.name()),
        (Instant::now(), Some(vec![ModelInfo::from(profile)])),
    );
    drop(cache);
    assert_eq!(listing.await.unwrap()[0].id, "nyxagent/test-cached-profile");
    assert!(calls.lock().await.is_empty());
    server.abort();
    let _ = server.await;
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn model_discovery_warms_capabilities_once_without_blocking_the_response() {
    use axum::routing::get;
    let db = connect_transaction_test_database("warm_models").await;
    engine::ensure_indexes(&db).await.unwrap();
    db.collection(USERS)
        .insert_one(test_user(OWNER, UserType::Person))
        .await
        .unwrap();
    let state = test_app_state(db);
    let model_hits = Arc::new(AtomicUsize::new(0));
    let capability_hits = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(tokio::sync::Notify::new());
    let models = model_hits.clone();
    let capabilities = capability_hits.clone();
    let gate = release.clone();
    let upstream = Router::new()
        .route("/v1/models",get(move || async move {
            models.fetch_add(1,Ordering::SeqCst);
            Json(json!({"data":[{"id":"nyxagent/research"}]}))
        }))
        .route("/v1/capabilities",get(move || async move {
            capabilities.fetch_add(1,Ordering::SeqCst);
            gate.notified().await;
            Json(json!({"reattach":{"protocol":"nyxagent-reattach-v1","credential_watch":{"interval_seconds":30,"model_request_max_age_seconds":15},"recent_events":32,"max_events":64,"max_event_bytes":65536,"retention_seconds":3600,"absence_retention_seconds":604800,"max_subscribers_per_response":8,"max_subscribers_per_owner":32}}))
        }));
    let original = register_upstream(&state, upstream).await;
    let token = crate::crypto::jwt::generate_access_token(
        &state.jwt_keys,
        &state.config,
        &Uuid::parse_str(OWNER).unwrap(),
        "proxy",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let (_, private) = crate::routes::build_router_with_state(state.clone());
    let router = private.with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/api/v1/assistant/nyxagent/models",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let read = || async {
        let response = client.get(&url).bearer_auth(&token).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.json::<Value>().await.unwrap()
    };
    assert_eq!(
        client.get(&url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(read().await[0]["id"], engine::DEFAULT_MODEL);
    assert_eq!(model_hits.load(Ordering::SeqCst), 0);
    assert_eq!(capability_hits.load(Ordering::SeqCst), 0);
    assert!(
        credentials::load_existing(&state.db, &state.encryption_keys, OWNER)
            .await
            .unwrap()
            .is_none()
    );
    engine::begin_turn(
        &state.db,
        OWNER,
        &engine::parse_turn(br#"{"text":"hello"}"#).unwrap(),
        &state.encryption_keys,
    )
    .await
    .unwrap();
    MODELS
        .lock()
        .await
        .remove(&format!("{}:{OWNER}", state.db.name()));
    readiness::observe_test_handoff_readiness(&state.db, true).await;
    flags::set_platform_override(
        &state.db,
        flags::TURN_HANDOFF_FLAG_KEY,
        &flags::FlagTarget::User(OWNER.into()),
        true,
        OWNER,
    )
    .await
    .unwrap();
    // Access-token owners can allow model discovery while requiring an
    // interactive decision for capabilities. A background GET must do neither
    // the operation nor the prompt, and must leave a future refresh possible.
    let service = assistant_service::resolve_admin_service_by_slug(&state.db, engine::SERVICE_SLUG)
        .await
        .unwrap();
    let configs = state
        .db
        .collection::<bson::Document>("service_approval_configs");
    let config_id = Uuid::new_v4().to_string();
    configs.insert_one(doc! {
        "_id": &config_id, "user_id": OWNER, "service_id": &service.id,
        "service_name": &service.name, "approval_required": false, "approval_mode": "per_request",
        "rules": [{"resource_pattern":"/v1/capabilities","effect":"require_approval","mode":"per_request"}],
        "created_at":bson::DateTime::now(), "updated_at":bson::DateTime::now(),
    }).await.unwrap();
    assert_eq!(read().await[0]["id"], "nyxagent/research");
    tokio::time::timeout(Duration::from_secs(5), state.shutdown.idle())
        .await
        .unwrap();
    assert_eq!(model_hits.load(Ordering::SeqCst), 1);
    assert_eq!(capability_hits.load(Ordering::SeqCst), 0);
    let mut auth = test_auth_user(OWNER);
    auth.auth_method = crate::mw::auth::AuthMethod::AccessToken;
    auth.scope = "proxy".into();
    let credential = metadata_credential(&state, &auth).await.unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        Box::pin(proxy_raw(
            &state,
            &auth,
            credential.raw_key.as_str(),
            "GET",
            "v1/capabilities",
            None,
            None,
            Some(
                crate::services::platform_manager_contract::NyxAgentDestination::for_service(
                    &service.id,
                    &service.base_url,
                ),
            ),
            Some(SERVER_TURN_POLICY),
            None,
            None,
            TurnOrigin::User,
            Some(crate::handlers::proxy::CapabilityWarmup),
        )),
    )
    .await
    .expect("warmup may not wait for an approval");
    assert!(
        matches!(result,Err(AppError::Forbidden(message)) if message == "Capability warmup requires approval")
    );
    for name in ["approval_requests", "notification_channels"] {
        assert_eq!(
            state
                .db
                .collection::<bson::Document>(name)
                .count_documents(doc! {"user_id":OWNER})
                .await
                .unwrap(),
            0
        );
    }
    configs.delete_one(doc! {"_id":config_id}).await.unwrap();
    MODELS
        .lock()
        .await
        .remove(&format!("{}:{OWNER}", state.db.name()));
    let before = model_hits.load(Ordering::SeqCst);
    let (first, second) = tokio::join!(read(), read());
    assert_eq!(first[0]["id"], "nyxagent/research");
    assert_eq!(first, second);
    // Hold the capability response until both lists have returned. The
    // subsequent admission joins the same lookup or consumes its result.
    tokio::time::timeout(Duration::from_secs(4), async {
        while capability_hits.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("background capability discovery");
    release.notify_one();
    let restart = restart_metadata(&state, &test_auth_user(OWNER), Some(SERVER_TURN_POLICY)).await;
    assert!(restart.deployment.is_some());
    assert_eq!(restart.models[0].id, "nyxagent/research");
    assert_eq!(read().await, first);
    assert_eq!(model_hits.load(Ordering::SeqCst) - before, 1);
    assert_eq!(capability_hits.load(Ordering::SeqCst), 1);
    server.abort();
    original.abort();
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn model_refresh_shares_one_result_and_preserves_owner_isolation() {
    use crate::services::assistant_nyxagent_model_cache::load;
    let db = connect_transaction_test_database("model_refresh").await;
    let reply =
        |id: &'static str| async move { Ok(Json(json!({"data":[{"id":id}]})).into_response()) };
    let mut leader = Box::pin(load(&db, OWNER, std::future::pending()));
    assert!(futures::poll!(&mut leader).is_pending());
    let mut follower = Box::pin(load(&db, OWNER, reply("nyxagent/research")));
    assert!(futures::poll!(&mut follower).is_pending());
    let other = load(&db, "other", reply("nyxagent/chat")).await.unwrap();
    assert_eq!(other[0].id, "nyxagent/chat");
    drop(leader);
    let final_read = load(&db, OWNER, async {
        panic!("unexpected duplicate model discovery")
    });
    let (first, second) = tokio::join!(biased; follower, final_read);
    assert_eq!(first.unwrap()[0].id, "nyxagent/research");
    assert_eq!(second.unwrap()[0].id, "nyxagent/research");
    db.drop().await.unwrap();
}
