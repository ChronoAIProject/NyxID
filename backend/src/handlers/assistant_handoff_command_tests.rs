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
        runtime::fetch_capabilities(&state, runtime::CapabilityLookup::CurrentCatalog, |_| async {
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
        Some(&3)
    );
    assert_eq!(
        stream_by_command.get("find:feature_flag_overrides"),
        Some(&5)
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
        stream_commands - identity_reads <= 121,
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
