use super::*;
use crate::handlers::assistant_team::execute_tool;
use crate::services::security_readiness_service as readiness;

const TOOL: &str = "nyxid__guild_ask_person";
const TEXT: &str = "Which release branch should we use?";
const REPLY: &str = "Use branch docs/export.";

fn path() -> String {
    format!("/v1/workspaces/{}/asks/{}", id("wsp"), id("ask"))
}

pub(super) fn answer(stub: &Remote) {
    let mut items = stub.ask_data.lock().unwrap();
    let ask = items.get_mut(&path()).unwrap();
    ask["state"] = json!("answered");
    ask["answered_by"] = ask["to"].clone();
    ask["answer"] = json!({"kind":"question","text":REPLY});
    ask["answered_at"] = json!(Utc::now().to_rfc3339());
}

enum Reply {
    Early,
    AfterRestart,
    Canceled,
}

#[tokio::test]
async fn specialist_without_workspace_tools_can_only_ask_the_person_who_gave_the_goal() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                use crate::models::assistant_agent::{self, AgentKind, AssistantAgent};
                let (mut state, owner, mut agent) = guild::sync::tests::setup().await;
                agent.kind = AgentKind::Specialist;
                agent.id = Uuid::new_v4().to_string();
                agent.name = "editor".into();
                state
                    .db
                    .collection::<AssistantAgent>(assistant_agent::COLLECTION_NAME)
                    .insert_one(&agent)
                    .await
                    .unwrap();
                let (stub, server) =
                    guild::sync::tests::publish_fixture(&mut state, &owner, &agent.id).await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                response(db, &thread).await;
                let chat = acks::chat_for_conversation(db, &thread)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    requester::goals::visible(db, &chat)
                        .await
                        .unwrap_or_default(),
                    [requester::goals::PERSON]
                );
                assert!(
                    Box::pin(execute_tool(
                        &state,
                        &chat,
                        "nyxid__guild_list_workspaces",
                        &json!({})
                    ))
                    .await
                    .1
                );
                let wrong = json!({"workspace":"a".repeat(64),"text":TEXT});
                assert!(Box::pin(execute_tool(&state, &chat, TOOL, &wrong)).await.1);
                let args = json!({"text":TEXT});
                let (data, error) = Box::pin(execute_tool(&state, &chat, TOOL, &args)).await;
                assert!(!error && data["pending"] == true, "{data}");
                modes::finish_model(db, &thread, "Waiting for the answer.").await;
                *stub.coordinator.lock().unwrap() = Some(format!("agt_{:026}", 2));
                let pending = store::owned(db, &row).await.unwrap();
                Box::pin(remote::settle(
                    &state,
                    db,
                    &pending,
                    Some(authorization::WAIT),
                ))
                .await
                .unwrap();
                assert_eq!(
                    stub.messages.lock().unwrap()[0].1["to"],
                    json!({"type":"member","id":id("mem")})
                );
                assert_eq!(stub.finishes.lock().unwrap()[0].1["until"]["type"], "asks");
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn mixed_fleet_allows_only_legacy_person_questions() {
    let (state, stub, server, row, chat, workspace) = registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                *stub.coordinator.lock().unwrap() = Some(id("agt"));
                let (row, chat, workspace) = Box::pin(rounds::coordinator_chat(&state)).await;
                (state, stub, server, row, chat, workspace)
            }),
        )
        .await;
    let db = &state.db;
    readiness::ready_test_replica(db).await;
    let older = readiness::overlapping_test_replica(db).await;
    readiness::remove_test_replica_capability(db, &older, "assistant:guild-person-question-v2")
        .await;
    question::ready(db).await.unwrap();
    let args = json!({"workspace":workspace,"text":TEXT});
    let prepare = |args| {
        Box::pin(requester::goals::prepare(
            &state,
            &chat,
            requester::goals::PERSON,
            args,
        ))
    };
    assert!(prepare(&args).await.is_ok());
    let implicit = json!({"text":TEXT});
    let (reply, error) = Box::pin(execute_tool(&state, &chat, TOOL, &implicit)).await;
    assert!(error);
    assert!(
        reply["message"]
            .as_str()
            .is_some_and(|message| message.contains("nyxid__guild_list_workspaces")),
        "{reply}"
    );
    *stub.coordinator.lock().unwrap() = Some(format!("agt_{:026}", 2));
    let (list, error) = Box::pin(execute_tool(
        &state,
        &chat,
        "nyxid__guild_list_workspaces",
        &json!({}),
    ))
    .await;
    assert!(!error);
    let other = json!({"workspace":list["workspaces"][0]["workspace"],"text":TEXT});
    assert!(other["workspace"].is_string());
    assert!(prepare(&other).await.is_err());
    *stub.coordinator.lock().unwrap() = Some(id("agt"));
    for tools in ["read", "off"] {
        db.collection::<Document>(guild_share::COLLECTION_NAME)
            .update_one(
                doc! {"agent_id":&row.agent_id},
                doc! {"$set":{"tools":tools}},
            )
            .await
            .unwrap();
        let names = requester::goals::visible(db, &chat)
            .await
            .unwrap_or_default();
        assert!(!names.contains(&requester::goals::PERSON));
        assert!(prepare(&args).await.is_err());
    }
    assert!(!store::owned(db, &row).await.unwrap().question_pending);
    readiness::stop_test_replica(db).await;
    server.abort();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn early_answer_resumes_only_the_same_goal_and_thread() {
    registration::TEST_READY
        .scope((), Box::pin(roundtrip(Reply::Early)))
        .await;
}

#[tokio::test]
async fn restart_reuses_the_question_and_pause_then_reads_the_exact_answer() {
    registration::TEST_READY
        .scope((), Box::pin(roundtrip(Reply::AfterRestart)))
        .await;
}

#[tokio::test]
async fn canceled_question_keeps_the_goal_behind_the_interruption_guard() {
    registration::TEST_READY
        .scope((), Box::pin(roundtrip(Reply::Canceled)))
        .await;
}

async fn roundtrip(reply: Reply) {
    let restart = matches!(reply, Reply::AfterRestart);
    let (state, _, stub, server) = guild::sync::tests::fixture().await;
    let db = &state.db;
    *stub.coordinator.lock().unwrap() = Some(id("agt"));
    // The person who gave the goal is not the owner of this agent.
    let giver = format!("mem_{:026}", 2);
    *stub.goal_originator.lock().unwrap() = Some(giver.clone());
    *stub.owner_display.lock().unwrap() = Some("Requester".into());
    let (row, chat, workspace) = Box::pin(rounds::coordinator_chat(&state)).await;
    let thread = engine::get(db, &row.user_id, &chat.conversation_id)
        .await
        .unwrap();
    modes::mode(db, &row.agent_id, "nyxmode").await;
    // A consumed action can leave its short redemption deadline on this run.
    jobs(db)
        .update_one(
            store::local(&row),
            doc! {"$set":{"arguments_until":DateTime::from_millis(1)}},
        )
        .await
        .unwrap();
    let args = json!({"workspace":workspace,"text":TEXT});
    assert!(
        requester::goals::visible(db, &chat)
            .await
            .unwrap()
            .contains(&requester::goals::PERSON)
    );
    *stub.coordinator.lock().unwrap() = Some(format!("agt_{:026}", 2));
    assert!(Box::pin(execute_tool(&state, &chat, TOOL, &args)).await.1);
    *stub.coordinator.lock().unwrap() = Some(id("agt"));
    *stub.owner_display.lock().unwrap() = None;
    assert!(Box::pin(execute_tool(&state, &chat, TOOL, &args)).await.1);
    *stub.owner_display.lock().unwrap() = Some("Requester".into());
    let (data, error) = Box::pin(execute_tool(&state, &chat, TOOL, &args)).await;
    assert!(!error && data["pending"] == true, "{data}");
    assert!(!data.to_string().contains(TEXT));
    let saved = jobs(db)
        .clone_with_type::<Document>()
        .find_one(doc! {"_id":&row.id})
        .await
        .unwrap()
        .unwrap();
    assert!(saved.get_bool("question_pending").unwrap());
    assert!(!saved.to_string().contains(TEXT));
    guild::record::verify(COLLECTION_NAME, &state.encryption_keys, &saved)
        .await
        .unwrap();
    assert!(Box::pin(execute_tool(&state, &chat, TOOL, &args)).await.1);
    modes::finish_model(db, &thread, "I need one detail.").await;
    let mut current = store::owned(db, &row).await.unwrap();
    assert!(current.card.is_none() && current.question_pending);
    assert_eq!(current.phase, "settled");
    stub.early_answer
        .store(matches!(reply, Reply::Early), SeqCst);
    if restart {
        // Lose the first create response, then let another worker recover
        // from the encrypted intent and lose the pause response too.
        stub.uncertain.store(true, SeqCst);
        Box::pin(remote::settle(
            &state,
            db,
            &current,
            Some(authorization::WAIT),
        ))
        .await
        .unwrap();
        assert!(stub.finishes.lock().unwrap().is_empty());
        jobs(db)
            .update_one(
                doc! {"_id":&row.id,"phase":"settled","question_pending":true},
                doc! {"$currentDate":{"due_at":true}},
            )
            .await
            .unwrap();
        current = acquire(&state).await;
        assert!(current.epoch > row.epoch && current.question_pending);
        stub.finish_unavailable.store(true, SeqCst);
    }
    let mut wake = state.guild.as_ref().unwrap().wake.subscribe();
    let driver = Driver::default();
    Box::pin(drive(&state, db, current, &driver, &mut wake))
        .await
        .unwrap();
    if restart {
        jobs(db)
            .update_one(
                doc! {"_id":&row.id,"phase":"finishing"},
                doc! {"$currentDate":{"due_at":true}},
            )
            .await
            .unwrap();
        let retry = acquire(&state).await;
        assert_eq!(retry.phase, "finishing");
        Box::pin(drive(&state, db, retry, &driver, &mut wake))
            .await
            .unwrap();
        answer(&stub);
    }
    {
        let sends = stub.messages.lock().unwrap();
        let pauses = stub.finishes.lock().unwrap();
        let count = if restart { 2 } else { 1 };
        assert_eq!((sends.len(), pauses.len()), (count, count));
        assert_eq!(sends.first(), sends.last());
        assert_eq!(pauses.first(), pauses.last());
        assert_eq!(sends[0].1["to"], json!({"type":"member","id":giver}));
        assert_eq!(sends[0].1["held"], id("run"));
        assert_eq!(sends[0].1["text"], TEXT);
        assert!(sends[0].1.get("escalate_after_seconds").is_none());
        assert_eq!(
            pauses[0].1["until"],
            json!({"type":"asks","ask_ids":[id("ask")]})
        );
        assert_eq!(pauses[0].1["continuation"], row.id);
    }
    assert!(stub.resumes.lock().unwrap().is_empty());
    assert_eq!(driver.starts.load(SeqCst), 0);
    let waiting = jobs(db)
        .find_one(doc! {"_id":&row.id,"phase":"waiting","active":false})
        .await
        .unwrap()
        .unwrap();
    assert!(!waiting.answered && waiting.sealed.is_none() && waiting.arguments_until.is_none());
    assert!(store::acquire(db, &row.runtime_id).await.unwrap().is_none());
    stub.wake_with_edit();
    reoffer(&state, &stub, 5, 2).await;
    let reserved = store::reserve(db, &acquire(&state).await)
        .await
        .unwrap()
        .unwrap();
    let directory = Directory::connect(&state).await.ok().unwrap();
    let claim = remote::claim(&state, db, &reserved, &directory)
        .await
        .unwrap()
        .unwrap();
    let next = recovery::prepare(db, &claim).await.unwrap();
    let lease = remote::Session::resume(&state, db, &next)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.resumed_question, Some(id("ask")));
    if matches!(reply, Reply::Canceled) {
        stub.ask_data.lock().unwrap().get_mut(&path()).unwrap()["state"] = json!("canceled");
        Box::pin(input::start(&state, db, &next, &lease, &driver))
            .await
            .unwrap();
        let interrupted = store::owned(db, &next).await.unwrap();
        assert_eq!(interrupted.reason.as_deref(), Some(recovery::ACTIONS));
        Box::pin(remote::settle(
            &state,
            db,
            &interrupted,
            Some(recovery::ACTIONS),
        ))
        .await
        .unwrap();
        assert_eq!(
            stub.finishes.lock().unwrap()[1].1["until"]["type"],
            "authorization"
        );
        assert!(stub.resumes.lock().unwrap().is_empty());
        assert_eq!(driver.starts.load(SeqCst), 0);
        server.abort();
        db.drop().await.unwrap();
        return;
    }
    if restart {
        let original = stub.ask_data.lock().unwrap()[&path()].clone();
        for (field, value) in [
            ("state", json!("canceled")),
            ("answer", Value::Null),
            ("to", json!({"type":"member","id":id("mem")})),
            ("id", json!(format!("ask_{:026}", 2))),
            ("work_item_id", json!(format!("wrk_{:026}", 2))),
            ("from", json!({"type":"agent","id":format!("agt_{:026}",2)})),
            ("answered_by", json!({"type":"member","id":id("mem")})),
        ] {
            let mut wrong = original.clone();
            wrong[field] = value;
            stub.ask_data.lock().unwrap().insert(path(), wrong);
            assert!(
                Box::pin(question::answer(db, &next, &lease, &id("ask")))
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        stub.ask_data.lock().unwrap().insert(path(), original);
        assert_eq!(driver.starts.load(SeqCst), 0);
    }
    stub.discussion.items.lock().unwrap().push(discussion::note(
        &row.item,
        1,
        "While waiting for the requester",
    ));
    if restart {
        *stub.fail_read.lock().unwrap() = Some(("/comments".into(), 503));
    }
    // No copy of the answer was present in the new briefing.
    let (resumed, continued) = Box::pin(start(&state, &driver, &next, &lease)).await;
    assert_eq!(continued.id, thread.id);
    driver.assert_edited_turn();
    assert_eq!(resumed.item, row.item);
    assert!(resumed.approved_call.is_none());
    assert_eq!(
        jobs(db)
            .count_documents(doc! {"_id":&resumed.id,"continuation":true})
            .await
            .unwrap(),
        1
    );
    assert_eq!(driver.reports.lock().unwrap()[0].matches(REPLY).count(), 1);
    if restart {
        assert!(driver.reports.lock().unwrap()[0].contains("discussion could not be read"));
        assert_eq!(resumed.repeats, 0);
        assert_eq!(driver.starts.load(SeqCst), 1);
    } else {
        assert!(driver.reports.lock().unwrap()[0].contains("While waiting for the requester"));
    }
    assert_eq!(
        jobs(db)
            .count_documents(doc! {"_id":&row.id,"reason":"continued"})
            .await
            .unwrap(),
        1
    );
    server.abort();
    db.drop().await.unwrap();
}

async fn specialist_chat(state: &AppState, stub: &Remote) -> (Run, acks::ChatAuthority, Value) {
    let agent = stub.agent.lock().unwrap().clone();
    state
        .db
        .collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id":agent},
            doc! {"$set":{"kind":"specialist","name":"editor"}},
        )
        .await
        .unwrap();
    *stub.coordinator.lock().unwrap() = Some(id("agt"));
    Box::pin(rounds::coordinator_chat(state)).await
}

async fn narrow_tools(state: &AppState, row: &Run, tools: &str) {
    let choice = serde_json::from_value(json!({
        "workspace_id":row.workspace_id,"generation":row.generation,"tools":tools
    }))
    .unwrap();
    Box::pin(registration::update(
        state,
        &crate::test_utils::test_auth_user(&row.user_id),
        &row.agent_id,
        Some(choice),
    ))
    .await
    .unwrap();
    guild::sync::one(state, &row.runtime_id).await.unwrap();
}

#[tokio::test]
async fn pending_person_question_survives_turning_workspace_tools_off() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                let (row, chat, workspace) = specialist_chat(&state, &stub).await;
                let thread = engine::get(db, &row.user_id, &chat.conversation_id)
                    .await
                    .unwrap();
                let args = json!({"workspace":workspace,"text":TEXT});
                let (result, error) = Box::pin(execute_tool(&state, &chat, TOOL, &args)).await;
                assert!(!error && result["pending"] == true, "{result}");
                modes::finish_model(db, &thread, "Waiting for the answer.").await;
                narrow_tools(&state, &row, "off").await;
                let pending = store::owned(db, &row).await.unwrap();
                assert_eq!(pending.generation, row.generation + 1);
                assert!(!pending.revoked);
                Box::pin(remote::settle(
                    &state,
                    db,
                    &pending,
                    Some(authorization::WAIT),
                ))
                .await
                .unwrap();
                assert_eq!(stub.messages.lock().unwrap().len(), 1);
                assert_eq!(stub.finishes.lock().unwrap()[0].1["until"]["type"], "asks");
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn ask_every_time_reviews_the_question_before_sending() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                use crate::models::assistant_acknowledgement::{
                    AssistantAcknowledgement, COLLECTION_NAME as ACKS,
                };
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                let (row, chat, workspace) = specialist_chat(&state, &stub).await;
                modes::mode(&state.db, &row.agent_id, "ask_every_time").await;
                let args = json!({"workspace":workspace,"text":TEXT});
                let (identity, _, payload) = crate::handlers::mcp_transport::workspace_call(
                    &json!({"name":TOOL,"arguments":args}),
                )
                .unwrap();
                let call = authorization::dispatch(&state.db, &chat, identity, None)
                    .await
                    .unwrap()
                    .with_arguments(&state, payload);
                let (data, _) = authorization::CALL
                    .scope(call, Box::pin(execute_tool(&state, &chat, TOOL, &args)))
                    .await;
                assert_eq!(data["error"], "acknowledgement_required");
                let card = state
                    .db
                    .collection::<AssistantAcknowledgement>(ACKS)
                    .find_one(doc! {"conversation_id":&chat.conversation_id,"status":"pending"})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    card.confirmation.unwrap().workspace_request.unwrap().text,
                    TEXT
                );
                narrow_tools(&state, &row, "read").await;
                let saved = state
                    .db
                    .collection::<Document>(ACKS)
                    .find_one(doc! {"_id":&card.id})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(saved.get_str("status"), Ok("pending"));
                assert!(stub.messages.lock().unwrap().is_empty());
                assert!(
                    !store::owned(&state.db, &row)
                        .await
                        .unwrap()
                        .question_pending
                );
                server.abort();
                state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn old_replica_blocks_the_question_checkpoint() {
    let (state, stub, server, row, chat, workspace) = registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                *stub.coordinator.lock().unwrap() = Some(id("agt"));
                let (row, chat, workspace) = Box::pin(rounds::coordinator_chat(&state)).await;
                (state, stub, server, row, chat, workspace)
            }),
        )
        .await;
    let db = &state.db;
    readiness::ready_test_replica(db).await;
    let older = readiness::overlapping_test_replica(db).await;
    readiness::remove_test_replica_capability(db, &older, guild::PERSON_QUESTION_READINESS).await;
    assert!(
        registration::capability_ready(db, guild::MODES_READINESS)
            .await
            .unwrap()
    );
    assert!(matches!(
        question::ready(db).await,
        Err(AppError::SecurityReadinessUnavailable)
    ));
    assert!(
        Box::pin(execute_tool(
            &state,
            &chat,
            TOOL,
            &json!({"workspace":workspace,"text":TEXT})
        ))
        .await
        .1
    );
    assert!(!store::owned(db, &row).await.unwrap().question_pending);
    assert!(stub.messages.lock().unwrap().is_empty());
    readiness::stop_test_replica(db).await;
    server.abort();
    db.drop().await.unwrap();
}
