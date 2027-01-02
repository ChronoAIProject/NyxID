//! Real turn -> authenticated MCP callback -> schedule write -> failure/retry.
use super::*;

async fn tool_first_fixture(
    label: &str,
    delay_headers: bool,
    finish: bool,
) -> (
    AppState,
    Arc<Mutex<Vec<Value>>>,
    tokio::task::JoinHandle<()>,
) {
    let db = connect_transaction_test_database(label).await;
    engine::ensure_indexes(&db).await.unwrap();
    db.collection(USERS)
        .insert_one(test_user(OWNER, UserType::Person))
        .await
        .unwrap();
    let state = test_app_state(db);
    crate::services::assistant_settings_service::update(
        &state.db,
        OWNER,
        crate::services::assistant_settings_service::Update {
            timezone: Some("Asia/Shanghai".into()),
            access_mode: Some(crate::models::assistant_settings::AccessMode::Autopilot),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let results = Arc::new(Mutex::new(Vec::new()));
    let saved = results.clone();
    let callback_state = state.clone();
    let server = register_upstream(&state, Router::new().route("/v1/responses", post(
        move |headers: HeaderMap| {
            let state = callback_state.clone();
            let results = saved.clone();
            async move {
                // NyxAgent receives the thread key as Bearer, then uses
                // x-api-key for its stateless MCP callback (Bearer here is JWT).
                let retry = !results.lock().await.is_empty();
                let mut arguments = json!({
                    "label":"iOS QA Automation", "instruction":"Post only the QA check. Do not run now.",
                    "schedule":{"kind":"at", "at":"2099-12-31T23:00:00+08:00"}
                });
                let params = if retry {
                    json!({"name":"nyx__call_tool", "arguments":{
                        "tool_name":"nyxid__create_schedule", "arguments_json":arguments.to_string()}})
                } else {
                    // Full access needs no card, but a stale approval handle must
                    // not make an otherwise identical retry a different write.
                    arguments["acknowledgement_id"] = json!("previous-confirmation");
                    json!({"name":"nyxid__create_schedule", "arguments":arguments})
                };
                let request = Request::builder().method("POST").uri("/mcp")
                    .header("x-api-key", headers.get("authorization").unwrap().to_str().unwrap().strip_prefix("Bearer ").unwrap())
                    .header("content-type", "application/json")
                    .body(Body::from(json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                        "params":params}).to_string())).unwrap();
                let response = Box::pin(crate::handlers::mcp_transport::mcp_post(
                    State(state), axum::Extension(BillingRoutePolicy::Metered(
                        crate::services::billing::BillingIngress::Mcp)), request)).await;
                let bytes = axum::body::to_bytes(response.into_body(), 1_000_000).await.unwrap();
                results.lock().await.push(serde_json::from_slice(&bytes).unwrap());
                let delay = if finish { Duration::from_millis(850) } else { Duration::from_secs(10) };
                if delay_headers { tokio::time::sleep(delay).await; }
                let stream = async_stream::stream! {
                    if !delay_headers { tokio::time::sleep(delay).await; }
                    yield Ok::<_, Infallible>(axum::body::Bytes::from(format!("data: {}\n\n", json!({
                        "type":"response.completed","sequence_number":0,
                        "response":{"id":RESPONSE,"conversation":{"id":SESSION},"status":"completed",
                            "output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Done"}]}]}
                    }))));
                };
                ([("content-type", "text/event-stream")], Body::from_stream(stream)).into_response()
            }
        }
    ))).await;
    (state, results, server)
}

fn tool_first_bounds() {
    TEST_STREAM_BOUNDS.with(|bounds| {
        bounds.set(Some(StreamBounds {
            first_byte: Duration::from_millis(700),
            no_progress: Duration::from_secs(3),
            transport_idle: Duration::from_secs(2),
            turn_cap: Duration::from_secs(30),
        }))
    });
}

#[tokio::test]
async fn first_byte_outcome_schedule_created_before_timeout_and_retry_is_fenced() {
    tool_first_bounds();
    let (state, results, server) = tool_first_fixture("first_byte_schedule", true, false).await;
    let failed = run_turn_to_reply(&state).await;
    assert_eq!(failed.error_code.as_deref(), Some("first_byte_timeout"));
    assert_eq!(failed.error_detail.as_ref().unwrap().stage, "first_byte");
    assert_eq!(failed.turn_metadata.as_ref().unwrap().attempts, Some(1));
    assert!(failed.text.is_empty());
    assert_eq!(failed.activity_count, Some(1), "{:?}", results.lock().await);
    assert!(
        failed.activities[0]
            .retry_identity
            .as_deref()
            .is_some_and(|d| !d.starts_with("v2:"))
    );
    assert!(
        failed.activities[0]
            .business_identity
            .as_deref()
            .is_some_and(|d| d.starts_with("v2:"))
    );
    assert_ne!(
        failed.activities[0].digest,
        failed.activities[0].retry_identity
    );
    assert_eq!(failed.activities[0].label, "nyxid__create_schedule");
    assert_eq!(
        failed.activities[0].status,
        "completed",
        "{:?}",
        results.lock().await
    );
    let outcome = serde_json::to_value(MessageResponse::from(failed.clone())).unwrap();
    assert_eq!(outcome["action_outcome"]["complete"], true);
    assert_eq!(
        outcome["action_outcome"]["actions"][0]["summary"],
        "Created a scheduled automation"
    );
    assert!(
        outcome["action_outcome"]["retry_warning"]
            .as_str()
            .unwrap()
            .contains("Retrying may repeat it")
    );
    assert_eq!(
        state
            .db
            .collection::<bson::Document>(crate::models::trigger::COLLECTION_NAME)
            .count_documents(doc! {"user_id": OWNER})
            .await
            .unwrap(),
        1
    );

    let mut request = turn_request(Some(&failed.conversation_id));
    *request.body_mut() = Body::from(
        json!({"conversation_id":failed.conversation_id,
        "text":"hello", "retry_of":failed.turn_id})
        .to_string(),
    );
    let retry = turns(State(state.clone()), test_auth_user(OWNER), request)
        .await
        .unwrap();
    axum::body::to_bytes(retry.into_body(), 1_000_000)
        .await
        .unwrap();
    settled(&state).await;
    let results = results.lock().await;
    assert_eq!(results.len(), 2, "no automatic retry of ambiguous timeout");
    assert_eq!(results[0]["result"]["isError"], false, "{}", results[0]);
    assert_eq!(results[1]["result"]["isError"], true, "{}", results[1]);
    assert!(results[1].to_string().contains("retry_duplicate_action"));
    assert_eq!(
        state
            .db
            .collection::<bson::Document>(crate::models::trigger::COLLECTION_NAME)
            .count_documents(doc! {"user_id": OWNER})
            .await
            .unwrap(),
        1
    );
    let retried = engine::messages(&state.db, OWNER, &failed.conversation_id, 1, None)
        .await
        .unwrap()
        .pop()
        .unwrap();
    let retry_outcome = serde_json::to_value(MessageResponse::from(retried)).unwrap();
    assert!(
        retry_outcome["action_outcome"]["actions"][0]["summary"]
            .as_str()
            .unwrap()
            .starts_with("Previously completed; not repeated")
    );
    server.abort();
}

#[tokio::test]
async fn first_byte_tool_first_extends_same_header_and_body_request() {
    tool_first_bounds();
    for delay_headers in [true, false] {
        let (state, results, server) =
            tool_first_fixture("tool_first_progress", delay_headers, true).await;
        let reply = run_turn_to_reply(&state).await;
        assert_eq!(reply.status, "completed", "{:?}", reply.error_code);
        assert_eq!(reply.text, "Done");
        assert_eq!(results.lock().await.len(), 1);
        server.abort();
    }
}

#[tokio::test]
async fn first_byte_old_continuation_activity_does_not_extend_deadline() {
    let f = Box::pin(
        crate::services::assistant_authority_tests::orchestrator_fixture(
            "old_continuation_deadline",
        ),
    )
    .await;
    let turn = f.row.active_turn.as_ref().unwrap();
    engine::activity_started_with_digest(
        &f.state.db,
        &f.owner,
        &f.row.id,
        &turn.turn_id,
        "nyxid__create_schedule",
        Some("digest"),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    let mut deadline = crate::services::assistant_start_retry::FirstByteDeadline::new(
        Duration::from_millis(25),
        Duration::from_secs(5),
    );
    let start = tokio::time::Instant::now();
    let result = deadline
        .wait(
            &f.state.db,
            &f.row,
            tokio::time::sleep(Duration::from_secs(1)),
        )
        .await;
    assert!(result.is_err());
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn first_byte_outcome_legacy_uncertain_and_truncated_evidence() {
    let mut row = bson::from_document::<AssistantMessage>(doc! {
        "_id":"old", "conversation_id":"c", "user_id":OWNER, "seq":1_i64,
        "turn_id":"t", "role":"assistant", "text":"", "status":"failed",
        "created_at":bson::DateTime::now(), "activities":[], "attachments":[]
    })
    .unwrap();
    assert!(ActionOutcomeResponse::from_message(&row).is_none());
    row.activity_count = Some(0);
    assert_eq!(
        ActionOutcomeResponse::from_message(&row).unwrap().summary,
        "No actions were taken."
    );
    row.error_code = Some("outcome_unknown".into());
    let unknown = ActionOutcomeResponse::from_message(&row).unwrap();
    assert!(unknown.complete);
    assert!(unknown.retry_warning.is_none());
    assert_eq!(unknown.summary, "No actions were taken.");
    row.error_code = None;
    row.activity_count = Some(1);
    let incomplete = ActionOutcomeResponse::from_message(&row).unwrap();
    assert!(!incomplete.complete);
    assert!(incomplete.retry_warning.is_some());
    row.activities
        .push(crate::models::assistant_conversation::TurnActivity {
            action_class: None,
            memory_recovery: None,
            decision: None,
            retry_identity: None,
            business_identity: None,
            id: "a".into(),
            label: "nyxid__create_schedule".into(),
            status: "error".into(),
            digest: Some("digest".into()),
            machine: None,
            failure: None,
            service_outcome: None,
            started_at: Utc::now(),
            ended_at: Some(Utc::now()),
        });
    let uncertain = ActionOutcomeResponse::from_message(&row).unwrap();
    assert_eq!(uncertain.actions[0].status, "uncertain");
    assert!(!uncertain.actions[0].summary.contains("Created"));
    row.activity_count = Some(41);
    row.activities[0].status = "completed".into();
    assert!(!ActionOutcomeResponse::from_message(&row).unwrap().complete);
    row.status = "completed".into();
    assert!(ActionOutcomeResponse::from_message(&row).is_none());
}

fn failed_actions(code: &str, activities: Vec<bson::Document>) -> ActionOutcomeResponse {
    let row = bson::from_document::<AssistantMessage>(doc! {
        "_id":"reply", "conversation_id":"c", "user_id":OWNER, "seq":1_i64,
        "turn_id":"t", "role":"assistant", "text":"", "status":"failed", "error_code":code,
        "created_at":bson::DateTime::now(), "activity_count":activities.len() as i64,
        "activities":activities, "attachments":[]
    })
    .unwrap();
    ActionOutcomeResponse::from_message(&row).unwrap()
}

fn failed_call(label: &str) -> bson::Document {
    doc! {"id":label, "label":label, "status":"error",
    "started_at":bson::DateTime::now(), "ended_at":bson::DateTime::now()}
}

#[test]
fn failed_reply_distinguishes_local_and_provider_refusals() {
    for stage in [
        "policy_refusal",
        "invalid_request",
        "connection_unavailable",
    ] {
        let mut call = failed_call("send");
        call.insert("service_outcome", doc! {"stage":stage});
        let result = failed_actions("turn_lost", vec![call]);
        assert_eq!(result.actions[0].status, "refused");
        assert_eq!(result.actions[0].summary, "Refused: send");
        assert!(result.retry_warning.is_none());
    }
    let mut call = failed_call("send");
    call.insert("action_class", "change");
    call.insert(
        "service_outcome",
        doc! {"stage":"downstream", "downstream_status":403},
    );
    let result = failed_actions("turn_lost", vec![call]);
    assert_eq!(result.actions[0].status, "failed");
    assert_eq!(result.actions[0].summary, "Failed: send");
    assert!(result.retry_warning.is_none());
}

#[test]
fn failed_reply_only_names_completed_changes_in_the_warning() {
    let mut read = failed_call("lookup");
    read.insert("action_class", "read");
    read.insert("status", "completed");
    let mut write = failed_call("send");
    write.insert("action_class", "change");
    write.insert("status", "completed");
    let result = failed_actions("model_interrupted", vec![read, write]);
    assert_eq!(result.actions[0].status, "completed");
    assert_eq!(
        result.retry_warning.as_deref(),
        Some(
            "This request already did the following: Completed tool call: send. Retrying may repeat it."
        )
    );
}

#[test]
fn failed_reply_unknown_outcome_depends_on_unfinished_calls() {
    let mut call = failed_call("lookup");
    call.insert("action_class", "read");
    let ended = failed_actions("outcome_unknown", vec![call.clone()]);
    assert!(ended.complete);
    assert!(ended.retry_warning.is_none());
    call.remove("ended_at");
    call.insert("status", "running");
    let running = failed_actions("outcome_unknown", vec![call]);
    assert!(!running.complete);
    assert!(running.retry_warning.is_some());
}

#[test]
fn failed_reply_legacy_actions_are_never_classified_by_label() {
    let mut call = failed_call("nyxid__list_schedules");
    let old = failed_actions("idle_timeout", vec![call.clone()]);
    assert_eq!(old.actions[0].status, "uncertain");
    assert_eq!(
        old.actions[0].summary,
        "Outcome uncertain: nyxid__list_schedules"
    );
    assert_eq!(
        old.summary,
        "Some actions may have taken effect. Review their results before trying again."
    );
    assert_eq!(
        old.retry_warning.as_deref(),
        Some("Some actions may already have taken effect. Retrying may repeat them.")
    );
    call.insert("status", "completed");
    let old = failed_actions("idle_timeout", vec![call]);
    assert_eq!(
        old.actions[0].summary,
        "Completed tool call: nyxid__list_schedules"
    );
    assert!(old.retry_warning.is_some());
}

#[test]
fn failed_reply_unconfirmed_change_and_unknown_tool_are_uncertain() {
    let mut call = failed_call("send");
    call.insert("action_class", "change");
    call.insert(
        "service_outcome",
        doc! {"stage":"response_body","downstream_status":403},
    );
    let result = failed_actions("model_silent", vec![call, failed_call("unknown_tool")]);
    for item in result.actions {
        assert_eq!(item.status, "uncertain");
    }
    assert!(result.retry_warning.is_some());
}

#[test]
fn failed_reply_model_errors_keep_fixed_public_messages() {
    for (code, message) in [
        ("model_silent", "The AI model stopped answering."),
        (
            "model_connection_lost",
            "The connection to the AI model was lost.",
        ),
    ] {
        let error = engine::TurnError::new(code);
        assert_eq!(error.code, code);
        assert_eq!(error.message.as_ref(), message);
    }
}

#[test]
fn failed_reply_legacy_refusal_may_follow_a_redirect() {
    let mut call = failed_call("send");
    call.insert(
        "service_outcome",
        doc! {"stage":"downstream","downstream_status":403},
    );
    let report = failed_actions("turn_lost", vec![call]);
    assert_eq!(report.actions[0].status, "uncertain");
    assert!(report.retry_warning.is_some());
}

#[test]
fn failed_reply_requesting_call_does_not_prove_the_decision_outcome() {
    for kind in ["approval", "acknowledgement"] {
        for state in [
            "waiting",
            "allowed",
            "cancelled",
            "denied",
            "expired",
            "unavailable",
            "failed",
            "completed",
        ] {
            let mut call = failed_call("send");
            call.insert(
                "decision",
                doc! {"kind":kind,"id":"card","state":state,"executing":false},
            );
            call.insert("service_outcome", doc! {"stage":"policy_refusal"});
            let report = failed_actions("turn_lost", vec![call]);
            let expected = if state == "completed" {
                "completed"
            } else {
                "uncertain"
            };
            assert_eq!(report.actions[0].status, expected, "{kind} {state}");
            assert!(report.retry_warning.is_some());
        }
    }
}

#[tokio::test]
async fn failed_reply_confirmation_used_in_a_later_turn_can_still_be_uncertain() {
    use crate::models::{assistant_acknowledgement, assistant_conversation::TurnActivity};
    let f = crate::services::assistant_authority_tests::orchestrator_fixture("later_confirmation")
        .await;
    let mut call = failed_call("send");
    call.insert(
        "decision",
        doc! {"kind":"acknowledgement","id":"card","state":"waiting","executing":false},
    );
    call.insert("service_outcome", doc! {"stage":"policy_refusal"});
    let mut activity: TurnActivity = bson::from_document(call).unwrap();
    f.state
        .db
        .collection::<bson::Document>(assistant_acknowledgement::COLLECTION_NAME)
        .insert_one(
            doc! {"_id":"card","conversation_id":&f.row.id,"user_id":&f.owner,
            "status":"used","activity_execution":{"conversation_id":&f.row.id,"turn_id":"later",
                "activity_id":"second","status":"failed"}},
        )
        .await
        .unwrap();
    crate::services::assistant_activity_decision::refresh(
        &f.state.db,
        &f.owner,
        &f.row.id,
        vec![&mut activity],
    )
    .await
    .unwrap();
    assert_eq!(activity.decision.as_ref().unwrap().state, "failed");
    assert_eq!(
        engine::action_effect(&activity),
        engine::ActionEffect::Uncertain
    );
}

#[test]
fn failed_reply_full_activity_list_requires_review() {
    let mut call = failed_call("lookup");
    call.insert("action_class", "read");
    let report = failed_actions("turn_lost", vec![call; 40]);
    assert!(!report.complete);
    assert!(report.retry_warning.is_some());
}

async fn check_failed_activity(mut activity: bson::Document, total: i64, expected: &str) {
    use crate::models::{approval_request, assistant_message};
    let f =
        crate::services::assistant_authority_tests::orchestrator_fixture("failed_activity").await;
    let db = &f.state.db;
    let id = Uuid::new_v4().to_string();
    if let Ok(decision) = activity.get_document_mut("decision") {
        let card = Uuid::new_v4().to_string();
        decision.insert("id", &card);
        db.collection::<bson::Document>(approval_request::COLLECTION_NAME)
            .insert_one(doc! {"_id": &card, "user_id":&f.owner, "status":"approved",
            "activity_execution":{"status":"failed","conversation_id":&f.row.id,
                "turn_id":&f.chat.turn_id,"activity_id":"call"}})
            .await
            .unwrap();
    }
    engine::finish_turn(
        db,
        &f.row,
        &f.row.credential_api_key_id,
        &id,
        &TurnResult {
            text: String::new(),
            session_id: None,
            response_id: None,
            error: Some(engine::TurnError::new("model_silent")),
        },
    )
    .await
    .unwrap();
    db.collection::<bson::Document>(assistant_message::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"activities":[activity],"activity_count":1_i64,"activity_total":total}},
        )
        .await
        .unwrap();
    let Json(page) = history(
        State(f.state.clone()),
        test_auth_user(&f.owner),
        Path(f.row.id.clone()),
        Query(HistoryQuery {
            card: None,
            limit: None,
            before_seq: None,
        }),
    )
    .await
    .unwrap();
    let reply = page.messages.iter().find(|m| m.id == id).unwrap();
    let report = reply.action_outcome.as_ref().unwrap();
    assert_eq!(report.complete, expected == "available");
    assert_eq!(report.retry_warning.is_none(), expected == "available");
    let Json(focused) = recovery(
        State(f.state.clone()),
        test_auth_user(&f.owner),
        Path((f.row.id.clone(), id)),
    )
    .await
    .unwrap();
    let retry: engine::TurnRequest = serde_json::from_value(json!({"conversation_id":f.row.id,
        "text":focused.text,"retry_of":reply.turn_id}))
    .unwrap();
    let admitted = engine::begin_turn(db, &f.owner, &retry, &f.state.encryption_keys).await;
    assert_eq!(reply.recovery.as_ref().unwrap().status, expected);
    assert_eq!(focused.status, expected, "{}", focused.reason);
    if expected == "available" {
        admitted.unwrap();
    } else {
        assert!(matches!(admitted, Err(AppError::Conflict(_))));
    }
}

#[tokio::test]
async fn failed_reply_retry_checks_the_total_even_when_the_count_matches() {
    let mut call = failed_call("call");
    call.insert("action_class", "read");
    check_failed_activity(call, 2, "review").await;
}

#[tokio::test]
async fn failed_reply_retry_refreshes_approved_execution_in_history_recovery_and_admission() {
    for (class, status) in [("read", 503), ("change", 403)] {
        let mut call = failed_call("call");
        call.insert("action_class", class);
        call.insert(
            "decision",
            doc! {"kind":"approval","executing":true,"state":"allowed"},
        );
        call.insert(
            "service_outcome",
            doc! {"stage":"downstream","downstream_status":status},
        );
        Box::pin(check_failed_activity(call, 1, "available")).await;
    }
}
