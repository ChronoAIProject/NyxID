use super::*;
use crate::models::assistant_acknowledgement::{AssistantAcknowledgement, COLLECTION_NAME as ACKS};
use crate::services::assistant_action_cards;
use acks::{ActionFacts, Gate, OwnerActionClass::*};

async fn mode(db: &Database, agent: &str, value: &str) {
    db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id":agent},
            doc! {"$set":{"access_mode_override":value}},
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn workspace_uses_the_same_modes_for_every_requester() {
    registration::TEST_READY
        .scope((), async {
            for other in [false, true] {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                if other {
                    *stub.creator.lock().unwrap() =
                        Some(json!({"type":"member","id":format!("mem_{:026}",7)}));
                }
                let db = &state.db;
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                let chat = acks::chat_for_conversation(db, &thread)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(chat.confirmation_policy, None);
                for name in ["autopilot", "nyxmode", "ask_every_time"] {
                    mode(db, &row.agent_id, name).await;
                    for class in [Read, Change, Sensitive, Destructive] {
                        let gate =
                            acks::confirmation_needed(db, &chat, ActionFacts::of(class), false)
                                .await
                                .unwrap();
                        match (name, class) {
                            (_, Read) | ("nyxmode", Change) | ("autopilot", Change) => {
                                assert_eq!(gate, Gate::Proceed)
                            }
                            ("autopilot", _) => assert!(matches!(gate, Gate::AutoAllowed(_))),
                            _ => assert!(matches!(gate, Gate::Ask(_))),
                        }
                    }
                    assert!(matches!(
                        acks::confirmation_needed_with_org(
                            db,
                            &chat,
                            ActionFacts::of(Change),
                            false,
                            acks::OrgInstructionRequirement::Required
                        )
                        .await
                        .unwrap(),
                        Gate::Ask(_)
                    ));
                }
                turn::lost(db, &row).await.unwrap();
                server.abort();
                db.drop().await.unwrap();
            }
        })
        .await;
}

const TOOL: &str = "nyxid__set_service_enabled";
use crate::handlers::mcp_transport::workspace_call;

fn pending() -> String {
    workspace_call(&json!({"name":TOOL,"arguments":{"service_id":"fixture","enabled":false}}))
        .unwrap()
        .0
}

#[tokio::test]
async fn machine_retests_service_rereads_and_separate_result_queries_do_not_write_the_run() {
    registration::TEST_READY.scope((), Box::pin(async {
        let (state, _, _, server) = guild::sync::tests::fixture().await;
        let db = &state.db;
        let (held, session) = ready(&state).await;
        let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
        let chat = acks::chat_for_conversation(db, &thread).await.unwrap().unwrap();
        let raw = jobs(db).clone_with_type::<Document>();
        let before = raw.find_one(doc!{"_id":&row.id}).await.unwrap().unwrap();
        let tests = json!({"name":"nyx__machine_exec","arguments":{"command":"cargo test"}});
        let list = json!({"name":"issues__list","arguments":{"state":"open"}});
        let create = json!({"name":"issues__create","arguments":{"title":"fixture"}});
        let part = |q: &str| json!({"name":"nyx__call_tool","arguments":{"tool_name":"docs__get","arguments":{"id":"one"},"result_query":q}});
        for params in [tests.clone(),tests,list.clone(),create,list,part("First section"),part("Second section")] {
            let (identity, card, _) = workspace_call(&params).unwrap();
            let call = authorization::dispatch(db,&chat,identity,card.as_deref()).await.unwrap();
            authorization::CALL.scope(call,async {assert!(!authorization::retrying())}).await;
        }
        assert_eq!(raw.find_one(doc!{"_id":&row.id}).await.unwrap().unwrap(),before);
        turn::lost(db, &row).await.unwrap();
        server.abort();
        db.drop().await.unwrap();
    })).await;
}

async fn ask(state: &AppState, thread: &AssistantConversation) -> AssistantAcknowledgement {
    ask_for(state, thread, "fixture").await
}

async fn ask_for(
    state: &AppState,
    thread: &AssistantConversation,
    service: &str,
) -> AssistantAcknowledgement {
    let db = &state.db;
    let chat = acks::chat_for_conversation(db, thread)
        .await
        .unwrap()
        .unwrap();
    let need = acks::confirmation_needed(db, &chat, ActionFacts::of(Change), false)
        .await
        .unwrap()
        .ask()
        .unwrap();
    let args = json!({"service_id":service,"enabled":false});
    let (identity, _, _) = workspace_call(&json!({"name":TOOL,"arguments":args})).unwrap();
    let call = authorization::dispatch(db, &chat, identity, None)
        .await
        .unwrap();
    let call = call.with_arguments(state, json!({"name":TOOL,"arguments":args}));
    let result = authorization::CALL
        .scope(
            call,
            Box::pin(acks::confirm_action(
                db,
                &chat,
                TOOL,
                &args,
                &need,
                "Disable service",
            )),
        )
        .await
        .unwrap();
    assert!(result.is_some());
    db.collection::<AssistantAcknowledgement>(ACKS)
        .find_one(doc! {"conversation_id":&thread.id,"status":"pending"})
        .await
        .unwrap()
        .unwrap()
}

async fn roundtrip(allow: bool, early: bool, expire: bool) {
    let (state, _, stub, server) = guild::sync::tests::fixture().await;
    let db = &state.db;
    let (held, session) = ready(&state).await;
    mode(db, &held.agent_id, "ask_every_time").await;
    let driver = Driver::default();
    let (row, thread) = start(&state, &driver, &held, &session).await;
    response(db, &thread).await;
    let card = ask(&state, &thread).await;
    assert_eq!(card.continuation_receipt_id.as_ref(), Some(&row.id));
    assert!(check_turn(db, &thread).await.is_err());
    let decide = || {
        Box::pin(acks::decide(
            db,
            &thread.user_id,
            &thread.id,
            &card.id,
            allow,
        ))
    };
    if early {
        decide().await.unwrap();
    }
    if !early {
        let result = engine::TurnResult {
            text: "Waiting for your decision".into(),
            session_id: Some("test-session".into()),
            response_id: Some("test-response".into()),
            error: None,
        };
        Box::pin(engine::finish_turn(
            db,
            &thread,
            &thread.credential_api_key_id,
            &Uuid::new_v4().to_string(),
            &result,
        ))
        .await
        .unwrap();
        assert_eq!(store::owned(db, &row).await.unwrap().phase, "settled");
    }
    let row = store::owned(db, &row).await.unwrap();
    Box::pin(remote::settle(&state, db, &row, Some(authorization::WAIT)))
        .await
        .unwrap();
    assert_eq!(
        stub.finishes.lock().unwrap()[0].1["until"]["type"],
        "authorization"
    );
    assert_eq!(
        jobs(db)
            .count_documents(doc! {"active":true})
            .await
            .unwrap(),
        0
    );
    assert!(
        engine::get_public(db, &thread.user_id, &thread.id)
            .await
            .is_err()
    );
    if allow && !early {
        // Same agent, same generation, same remote ID. Only the other
        // workspace is withdrawn while this approval is waiting.
        let other = super::workspaces::second(&state, &row.user_id, &row.agent_id).await;
        registration::withdraw(
            &state,
            &crate::test_utils::test_auth_user(&row.user_id),
            &row.agent_id,
            other.try_into().unwrap(),
            1,
        )
        .await
        .unwrap();
    }
    let mut parked = jobs(db)
        .clone_with_type::<Document>()
        .find_one(doc! {"_id":&row.id,"phase":"waiting"})
        .await
        .unwrap()
        .unwrap();
    assert!(
        guild::record::material(COLLECTION_NAME, &parked)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        parked.get_binary_generic("pending_arguments").is_ok(),
        !early || allow
    );
    guild::record::verify(COLLECTION_NAME, &state.encryption_keys, &parked)
        .await
        .unwrap();
    if allow {
        for key in ["_id", "user_id", "card", "pending_call"] {
            let mut moved = parked.clone();
            moved.insert(key, "wrong");
            assert!(
                guild::record::verify(COLLECTION_NAME, &state.encryption_keys, &moved)
                    .await
                    .is_err()
            )
        }
    }
    parked.insert("sealed", "unexpected");
    assert!(guild::record::material(COLLECTION_NAME, &parked).is_err());
    if !early {
        assert!(store::acquire(db, &row.runtime_id).await.unwrap().is_none());
        let list = Box::pin(assistant_action_cards::list(
            db,
            &row.user_id,
            assistant_action_cards::Tab::Pending,
            10,
            None,
        ))
        .await
        .unwrap();
        assert_eq!(list.0.len(), 1);
        mode(db, &row.agent_id, "nyxmode").await;
        decide().await.unwrap();
    }
    assert!(decide().await.is_err());
    let cards = db.collection::<AssistantAcknowledgement>(ACKS);
    if allow {
        // Recreate a queue wait longer than the action window by aging the
        // decision and its expiry together, without sleeping or extending it.
        let before = cards
            .find_one(doc! {"_id":&card.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(before.expires_at, card.expires_at);
        let wait = chrono::TimeDelta::minutes(25);
        cards
            .update_one(
                doc! {"_id":&card.id},
                doc! {"$set":{
                    "created_at": DateTime::from_chrono(before.created_at - wait),
                    "decided_at": DateTime::from_chrono(before.decided_at.unwrap() - wait),
                    "expires_at": DateTime::from_chrono(before.expires_at - wait)
                }},
            )
            .await
            .unwrap();
    }
    if allow && !early {
        stub.stopped.store(true, SeqCst);
        let waiting = acquire(&state).await;
        Box::pin(authorization::resume(&state, db, &waiting))
            .await
            .unwrap();
        assert!(stub.resumes.lock().unwrap().is_empty());
        assert!(
            store::acquire(db, &waiting.runtime_id)
                .await
                .unwrap()
                .is_none()
        );
        stub.stopped.store(false, SeqCst);
        notice(&state, 2, false).await;
    }
    let wake = acquire(&state).await;
    Box::pin(authorization::resume(&state, db, &wake))
        .await
        .unwrap();
    assert_eq!(stub.resumes.lock().unwrap()[0]["run_id"], id("run"));
    assert_eq!(driver.starts.load(SeqCst), 1);
    if allow && !early && !expire {
        // A stop between eligibility and claim must also preserve the decision.
        scenarios::reoffer(&state, &stub, 3, 2).await;
        stub.status.store(409, SeqCst);
        let mut wake = state.guild.as_ref().unwrap().wake.subscribe();
        Box::pin(drive(&state, db, acquire(&state).await, &driver, &mut wake))
            .await
            .unwrap();
        assert!(stub.stopped.load(SeqCst));
        assert_eq!(driver.starts.load(SeqCst), 1);
        stub.status.store(201, SeqCst);
        stub.stopped.store(false, SeqCst);
        notice(&state, 4, false).await;
    }
    scenarios::reoffer(&state, &stub, 5, 2).await;
    let row = store::reserve(db, &acquire(&state).await)
        .await
        .unwrap()
        .unwrap();
    let directory = Directory::connect(&state).await.ok().unwrap();
    let next = remote::claim(&state, db, &row, &directory)
        .await
        .unwrap()
        .unwrap();
    let next = recovery::prepare(db, &next).await.unwrap();
    let lease = remote::Session::resume(&state, db, &next)
        .await
        .unwrap()
        .unwrap();
    let admitted_after = Utc::now() - chrono::TimeDelta::seconds(1);
    let (next, continued) = start(&state, &driver, &next, &lease).await;
    assert_eq!(
        jobs(db)
            .count_documents(doc! {"admitted_at":{"$type":"date"},"continuation":{"$ne":true}})
            .await
            .unwrap(),
        1
    );
    {
        // The decision stands in NyxID's note, in the words of an ordinary
        // chat, and is never part of the workspace text.
        let texts = driver.reports.lock().unwrap();
        assert_eq!(&texts[0], texts.last().unwrap());
        assert!(!texts[0].contains(&card.id));
        let note = |c: &AssistantConversation| c.active_turn.as_ref().unwrap().note.clone();
        assert!(note(&thread).is_none());
        let note = note(&continued).unwrap();
        let status = if allow { "allowed" } else { "denied" };
        assert!(note.starts_with("This turn continues the same workspace task"));
        assert!(note.contains("The paused request was not carried out before the decision."));
        assert!(note.contains(&format!(
            "\n- {status}: action {TOOL} (acknowledgement_id {})",
            card.id
        )));
        assert_eq!(note.contains("Make the allowed call now, once"), allow);
        assert_eq!(note.contains("Continue another way if possible."), !allow);
        assert!(note.ends_with("Do not repeat actions that already finished."));
        // Room for the workspace instructions in front of it.
        assert!(note.chars().count() + 1000 <= limits::MAX_NOTE_CHARS);
    }
    assert_eq!(continued.id, thread.id);
    assert_eq!(
        continued.credential_api_key_id,
        thread.credential_api_key_id
    );
    assert_ne!(
        continued.active_turn.as_ref().unwrap().turn_id,
        thread.active_turn.as_ref().unwrap().turn_id
    );
    assert!(check_turn(db, &thread).await.is_err());
    let chat = acks::chat_for_conversation(db, &continued)
        .await
        .unwrap()
        .unwrap();
    let args = json!({"service_id":"fixture","enabled":false,"acknowledgement_id":card.id});
    assert!(
        !Box::pin(acks::consume_action(db, &chat, &card.id, TOOL, &json!({})))
            .await
            .unwrap()
    );
    let reviewed = authorization::review(db, &continued, &card.id)
        .await
        .unwrap()
        .unwrap();
    if allow {
        let window = chrono::TimeDelta::seconds(acks::ACTION_SECONDS);
        assert!(reviewed.expires_at >= admitted_after + window);
        assert!(reviewed.expires_at <= Utc::now() + window);
        if expire {
            cards
                .update_one(
                    doc! {"_id":&card.id},
                    doc! {"$set":{"expires_at":DateTime::from_millis(0)}},
                )
                .await
                .unwrap();
        }
    }
    let note = authorization::model_note(&state, &continued).await;
    if expire {
        let note = note.unwrap();
        assert!(note.contains("expired") && !note.contains("fixture"));
    } else {
        assert_eq!(note.unwrap().contains("fixture"), allow);
    }
    let wrapped = json!({"name":"nyx__call_tool","arguments":{"tool_name":TOOL,"arguments":args}});
    let (identity, handle, _) = workspace_call(&wrapped).unwrap();
    assert_eq!(identity, pending());
    assert_eq!(handle.as_deref(), Some(card.id.as_str()));
    // Without its card the approved call is not sent, but the agent learns
    // which card belongs to it. A refused one names none.
    if !expire {
        let unnamed = authorization::dispatch(db, &chat, pending(), None)
            .await
            .err()
            .unwrap()
            .to_string();
        assert_eq!(unnamed.contains(&card.id), allow, "{unnamed}");
    }
    mode(db, &row.agent_id, "autopilot").await;
    let fresh = authorization::dispatch(db, &chat, pending(), None).await;
    if expire {
        authorization::CALL
            .scope(fresh.unwrap(), async {
                assert!(!authorization::retrying());
                assert!(matches!(
                    acks::confirmation_needed(db, &chat, ActionFacts::of(Change), false)
                        .await
                        .unwrap(),
                    Gate::Ask(_)
                ));
            })
            .await;
    } else {
        assert!(fresh.is_err());
    }
    assert!(
        authorization::dispatch(db, &chat, pending(), Some("another"))
            .await
            .is_err()
    );
    // A different operation stays subject only to its normal mode.
    let other =
        workspace_call(&json!({"name":TOOL,"arguments":{"service_id":"fixture","enabled":true}}))
            .unwrap();
    authorization::dispatch(db, &chat, other.0, None)
        .await
        .unwrap();
    let reserve = || authorization::dispatch(db, &chat, identity.clone(), handle.as_deref());
    if allow && !expire {
        let call = reserve().await.unwrap();
        authorization::CALL
            .scope(
                call,
                Box::pin(async {
                    let need = acks::confirmation_needed(db, &chat, ActionFacts::of(Change), false)
                        .await
                        .unwrap()
                        .ask()
                        .unwrap();
                    assert!(
                        Box::pin(acks::confirm_action(
                            db,
                            &chat,
                            TOOL,
                            &args,
                            &need,
                            "Disable service"
                        ))
                        .await
                        .unwrap()
                        .is_none()
                    );
                }),
            )
            .await;
        // Once consumed, a fresh call without the handle is an ordinary
        // request. The spent card still cannot be consumed again.
        let call = authorization::dispatch(db, &chat, pending(), None)
            .await
            .unwrap();
        authorization::CALL
            .scope(call, async { assert!(!authorization::retrying()) })
            .await;
    } else {
        assert!(reserve().await.is_err());
    }
    assert!(
        !Box::pin(acks::consume_action(db, &chat, &card.id, TOOL, &args))
            .await
            .unwrap()
    );
    assert_eq!(
        jobs(db)
            .count_documents(doc! {"pending_arguments":{"$type":"binData"}})
            .await
            .unwrap(),
        0
    );
    turn::lost(db, &next).await.unwrap();
    let history = Box::pin(assistant_action_cards::list(
        db,
        &row.user_id,
        assistant_action_cards::Tab::History,
        10,
        None,
    ))
    .await
    .unwrap();
    assert_eq!(history.0.len(), 1);
    assert_eq!(history.0[0].id, card.id);
    assert_eq!(
        history.0[0].status,
        if allow { "approved" } else { "denied" }
    );
    let mut other = continued.clone();
    other.user_id = Uuid::new_v4().to_string();
    assert!(
        authorization::review(db, &other, &card.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        engine::get_public(db, &thread.user_id, &thread.id)
            .await
            .is_err()
    );
    server.abort();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn approval_after_a_long_queue_starts_its_one_use_window_at_admission() {
    registration::TEST_READY
        .scope((), Box::pin(roundtrip(true, false, false)))
        .await;
}

#[tokio::test]
async fn expired_approval_cannot_be_retried_in_full_access() {
    registration::TEST_READY
        .scope((), Box::pin(roundtrip(true, false, true)))
        .await;
}

#[tokio::test]
async fn denial_before_pause_remains_binding_in_full_access() {
    registration::TEST_READY
        .scope((), Box::pin(roundtrip(false, true, false)))
        .await;
}

#[tokio::test]
async fn withdrawn_share_or_reassignment_invalidates_a_waiting_card() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                for withdraw in [true, false] {
                    let (state, _, _, server) = guild::sync::tests::fixture().await;
                    let db = &state.db;
                    let (held, session) = ready(&state).await;
                    mode(db, &held.agent_id, "ask_every_time").await;
                    let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                    let card = ask(&state, &thread).await;
                    let row = store::owned(db, &row).await.unwrap();
                    Box::pin(remote::settle(&state, db, &row, Some(authorization::WAIT)))
                        .await
                        .unwrap();
                    if withdraw {
                        let mut tx = db.client().start_session().await.unwrap();
                        tx.start_transaction().await.unwrap();
                        registration::revoke_in_session(
                            db,
                            &mut tx,
                            &row.user_id,
                            Some(&row.agent_id),
                        )
                        .await
                        .unwrap();
                        tx.commit_transaction().await.unwrap();
                    } else {
                        push(
                            &state,
                            3,
                            "work_item.updated",
                            json!({"work_item":work(),"fields":["assignee"]}),
                        )
                        .await;
                    }
                    assert!(
                        Box::pin(acks::decide(db, &row.user_id, &thread.id, &card.id, true))
                            .await
                            .is_err()
                    );
                    let wake = acquire(&state).await;
                    Box::pin(authorization::resume(&state, db, &wake))
                        .await
                        .unwrap();
                    assert!(
                        authorization::review(db, &thread, &card.id)
                            .await
                            .unwrap()
                            .is_none()
                    );
                    assert_eq!(
                        db.collection::<Document>(ACKS)
                            .count_documents(doc! {"_id":&card.id,"status":"expired"})
                            .await
                            .unwrap(),
                        1
                    );
                    server.abort();
                    db.drop().await.unwrap();
                }
            }),
        )
        .await;
}

#[tokio::test]
async fn lease_loss_before_pause_cannot_be_reversed_by_an_approval() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                mode(db, &held.agent_id, "ask_every_time").await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                let card = ask(&state, &thread).await;
                jobs(db)
                    .update_one(
                        store::local(&row),
                        doc! {"$set":{"remote_until":DateTime::from_millis(0)}},
                    )
                    .await
                    .unwrap();
                assert!(
                    Box::pin(acks::decide(db, &row.user_id, &thread.id, &card.id, true))
                        .await
                        .is_err()
                );
                let current = store::owned(db, &row).await.unwrap();
                assert!(!current.answered);
                turn::lost(db, &current).await.unwrap();
                assert!(stub.resumes.lock().unwrap().is_empty());
                assert!(
                    authorization::review(db, &thread, &card.id)
                        .await
                        .unwrap()
                        .is_none()
                );
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

// A fresh model gets no tool history, original args, or out-of-band card id.
async fn fresh_model(state: &AppState, thread: &AssistantConversation) -> Value {
    let note = authorization::model_note(state, thread).await.unwrap();
    let mut data: Value = serde_json::from_str(note.lines().last().unwrap()).unwrap();
    let id = note
        .split_once("acknowledgement_id ")
        .unwrap()
        .1
        .split_once('.')
        .unwrap()
        .0;
    data["arguments"]["acknowledgement_id"] = json!(id);
    data
}

async fn finish_model(db: &Database, thread: &AssistantConversation, text: &str) {
    let result = engine::TurnResult {
        text: text.into(),
        session_id: Some("test-session".into()),
        response_id: Some("test-response".into()),
        error: None,
    };
    Box::pin(engine::finish_turn(
        db,
        thread,
        &thread.credential_api_key_id,
        &Uuid::new_v4().to_string(),
        &result,
    ))
    .await
    .unwrap();
}

#[tokio::test]
async fn oversized_call_gets_a_new_card_and_a_second_pause_has_only_its_own_arguments() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                mode(db, &held.agent_id, "ask_every_time").await;
                let (mut row, mut thread) =
                    start(&state, &Driver::default(), &held, &session).await;
                for step in 0..2 {
                    response(db, &thread).await;
                    let service = if step == 0 {
                        "z".repeat(limits::MAX_ACTION_BYTES)
                    } else {
                        "small".to_owned()
                    };
                    let card = Box::pin(ask_for(&state, &thread, &service)).await;
                    Box::pin(finish_model(db, &thread, "Waiting")).await;
                    row = store::owned(db, &row).await.unwrap();
                    assert_eq!(row.pending_arguments.is_some(), step == 1);
                    Box::pin(remote::settle(&state, db, &row, Some(authorization::WAIT)))
                        .await
                        .unwrap();
                    Box::pin(acks::decide(
                        db,
                        &thread.user_id,
                        &thread.id,
                        &card.id,
                        true,
                    ))
                    .await
                    .unwrap();
                    Box::pin(authorization::resume(&state, db, &acquire(&state).await))
                        .await
                        .unwrap();
                    scenarios::reoffer(&state, &stub, 3 + step as u64, 2 + step).await;
                    let offer = store::reserve(db, &acquire(&state).await)
                        .await
                        .unwrap()
                        .unwrap();
                    let directory = Directory::connect(&state).await.ok().unwrap();
                    let next = remote::claim(&state, db, &offer, &directory)
                        .await
                        .unwrap()
                        .unwrap();
                    let next = recovery::prepare(db, &next).await.unwrap();
                    let session = remote::Session::resume(&state, db, &next)
                        .await
                        .unwrap()
                        .unwrap();
                    (row, thread) =
                        Box::pin(start(&state, &Driver::default(), &next, &session)).await;
                    if step == 0 {
                        assert!(
                            thread
                                .active_turn
                                .as_ref()
                                .unwrap()
                                .note
                                .as_deref()
                                .unwrap()
                                .contains("32 KiB")
                        );
                        assert!(row.approved_call.is_none());
                        assert!(
                            authorization::model_note(&state, &thread)
                                .await
                                .unwrap()
                                .is_empty()
                        );
                        assert_eq!(
                            authorization::review(db, &thread, &card.id)
                                .await
                                .unwrap()
                                .unwrap()
                                .status,
                            "expired"
                        );
                    } else {
                        let data = fresh_model(&state, &thread).await;
                        assert_eq!(data["arguments"]["service_id"], "small");
                        assert_eq!(data["arguments"]["acknowledgement_id"], card.id);
                    }
                }
                turn::lost(db, &row).await.unwrap();
                assert_eq!(
                    jobs(db)
                        .count_documents(doc! {"pending_arguments":{"$type":"binData"}})
                        .await
                        .unwrap(),
                    0
                );
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await
}

#[tokio::test]
async fn a_blocked_model_result_fails_the_item_instead_of_submitting_it() {
    let reason = "The required action is unavailable.";
    let fallback = "This work could not be completed safely.";
    let raw = r#"{"nyxid_work":"blocked","reason":"The required action is unavailable."}"#;
    let json = format!("  ```json\n{raw}\n```  ");
    let plain = format!("```\n{raw}\n```");
    for (reply, expected) in [
        (raw, Some(reason)),
        (&json, Some(reason)),
        (&plain, Some(reason)),
        (r#"{"nyxid_work":"done","reason":"ok"}"#, Some(fallback)),
        (
            r#"{"nyxid_work":"blocked","reason":"one","extra":true}"#,
            Some(fallback),
        ),
        (r#"{"nyxid_work":"blocked"}"#, Some(fallback)),
        (
            "```json\n{\"nyxid_work\":\"blocked\",\"reason\":\"  \"}\n```",
            Some(fallback),
        ),
        (r#"{"nyxid_work":42,"reason":"one"}"#, Some(fallback)),
        ("The field nyxid_work is documented here.", None),
        (r#"{"example":"nyxid_work"}"#, None),
    ] {
        registration::TEST_READY
            .scope(
                (),
                Box::pin(async {
                    let (state, _, stub, server) = guild::sync::tests::fixture().await;
                    let db = &state.db;
                    let (held, session) = ready(&state).await;
                    let (row, thread) =
                        Box::pin(start(&state, &Driver::default(), &held, &session)).await;
                    response(db, &thread).await;
                    Box::pin(finish_model(db, &thread, reply)).await;
                    Box::pin(remote::settle(
                        &state,
                        db,
                        &store::owned(db, &row).await.unwrap(),
                        None,
                    ))
                    .await
                    .unwrap();
                    let sent = stub.finishes.lock().unwrap()[0].1.clone();
                    if let Some(message) = expected {
                        assert_eq!(sent["failure"]["message"], message);
                        assert_eq!(sent["failure"]["code"], "cannot_complete");
                        assert_eq!(sent["retryable"], false);
                        assert!(sent.get("result").is_none());
                    } else {
                        assert_eq!(sent["result"]["summary"], reply);
                    }
                    server.abort();
                    db.drop().await.unwrap();
                }),
            )
            .await
    }
}

#[tokio::test]
async fn approved_workspace_child_uses_the_resumed_lease_once() {
    registration::TEST_READY.scope((), async {
        use crate::handlers::assistant_team::execute_tool;
        const CREATE:&str="nyxid__guild_create_work";
        let (state,_,stub,server)=guild::sync::tests::fixture().await;
        let db=&state.db;
        let (held,session)=ready(&state).await;
        mode(db,&held.agent_id,"ask_every_time").await;
        let driver=Driver::default();
        let (row,thread)=start(&state,&driver,&held,&session).await;
        response(db,&thread).await;
        let chat=acks::chat_for_conversation(db,&thread).await.unwrap().unwrap();
        let (data,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_list_workspaces",&json!({}))).await;
        assert!(!error,"{}",data["error"]);
        let args=json!({"workspace":data["workspaces"][0]["workspace"],"agent_id":format!("agt_{:026}",2),
            "title":"Compare","goal":"Compare \"both\" options\n再比較一次。"});
        let (identity,_,payload)=workspace_call(&json!({"name":"nyx__call_tool","arguments":{"tool_name":CREATE,"arguments_json":args.to_string()}})).unwrap();
        let call=authorization::dispatch(db,&chat,identity,None).await.unwrap().with_arguments(&state,payload);
        let (reply,error)=authorization::CALL.scope(call,Box::pin(execute_tool(&state,&chat,CREATE,&args))).await;
        assert!(error);
        assert_eq!(reply["error"],"acknowledgement_required");
        let card=db.collection::<AssistantAcknowledgement>(ACKS)
            .find_one(doc!{"conversation_id":&thread.id,"status":"pending"}).await.unwrap().unwrap();
        assert!(stub.created.lock().unwrap().is_empty());
        let result=engine::TurnResult{text:"Waiting".into(),session_id:Some("test-session".into()),response_id:Some("test-response".into()),error:None};
        Box::pin(engine::finish_turn(db,&thread,&thread.credential_api_key_id,&Uuid::new_v4().to_string(),&result)).await.unwrap();
        let row=store::owned(db,&row).await.unwrap();
        Box::pin(remote::settle(&state,db,&row,Some(authorization::WAIT))).await.unwrap();
        Box::pin(acks::decide(db,&thread.user_id,&thread.id,&card.id,true)).await.unwrap();
        drop(args);
        drop(driver);
        let driver=Driver::default();
        Box::pin(authorization::resume(&state,db,&acquire(&state).await)).await.unwrap();
        scenarios::reoffer(&state,&stub,3,2).await;
        let row=store::reserve(db,&acquire(&state).await).await.unwrap().unwrap();
        let directory=Directory::connect(&state).await.ok().unwrap();
        let next=remote::claim(&state,db,&row,&directory).await.unwrap().unwrap();
        let next=recovery::prepare(db,&next).await.unwrap();
        let session=remote::Session::resume(&state,db,&next).await.unwrap().unwrap();
        let (next,thread)=start(&state,&driver,&next,&session).await;
        let mut parent=work();
        parent["run_id"]=json!(next.run_id);
        parent["fence"]=json!(next.fence);
        *stub.returned.lock().unwrap()=Some(parent);
        let chat=acks::chat_for_conversation(db,&thread).await.unwrap().unwrap();
        assert!(thread.active_turn.as_ref().unwrap().restart_admission.is_none());
        assert!(!thread.active_turn.as_ref().unwrap().note.as_ref().unwrap().contains("再比較"));
        assert!(!driver.reports.lock().unwrap()[0].contains("再比較"));
        assert!(!stub.finishes.lock().unwrap()[0].1.to_string().contains("再比較"));
        let restored=Box::pin(fresh_model(&state,&thread)).await;
        let (identity,handle,_)=workspace_call(&restored).unwrap();
        let args=restored["arguments"].clone();
        assert_eq!(restored["name"],CREATE);
        assert_eq!(handle.as_deref(),Some(card.id.as_str()));
        assert_eq!(args["goal"],"Compare \"both\" options\n再比較一次。");
        let call=authorization::dispatch(db,&chat,identity,Some(&card.id)).await.unwrap();
        let (reply,error)=authorization::CALL.scope(call,Box::pin(execute_tool(&state,&chat,CREATE,&args))).await;
        assert!(!error,"{} {}",reply["error"],reply["message"]);
        assert_eq!(reply["created"],true);
        let link=db.collection::<crate::models::guild_link::Link>(crate::models::guild_link::COLLECTION_NAME)
            .find_one(doc!{"child_card":true}).await.unwrap().unwrap();
        assert_eq!(link.parent.unwrap().run,next.id);
        assert_eq!(stub.created.lock().unwrap().len(),1);
        assert_eq!(jobs(db).count_documents(doc!{"pending_arguments":{"$type":"binData"}}).await.unwrap(),0);
        assert!(authorization::model_note(&state,&thread).await.unwrap().is_empty());
        assert!(!Box::pin(acks::consume_action(db,&chat,&card.id,CREATE,&args)).await.unwrap());
        server.abort();
        db.drop().await.unwrap();
    }).await
}

#[tokio::test]
async fn ask_every_time_held_messages_bind_neighbours_and_parent_without_a_card_or_run_loss() {
    registration::TEST_READY.scope((),Box::pin(async{
        use crate::handlers::assistant_team::execute_tool;
        let (state,_,stub,server)=guild::sync::tests::fixture().await;
        let db=&state.db;
        let parent=format!("wrk_{:026}",2);
        let neighbour=format!("wrk_{:026}",3);
        *stub.parent.lock().unwrap()=Some(parent.clone());
        let mut item=work();
        item["parent_id"]=json!(parent);
        *stub.returned.lock().unwrap()=Some(item);
        *stub.peers.lock().unwrap()=vec![json!({"work_item_id":neighbour,"key":"T-3","title":"Peer","assignee":{"type":"agent","id":format!("agt_{:026}",2)}})];
        let (held,session)=ready(&state).await;
        mode(db,&held.agent_id,"ask_every_time").await;
        let driver=Driver::default();
        let (row,thread)=start(&state,&driver,&held,&session).await;
        response(db,&thread).await;
        let chat=acks::chat_for_conversation(db,&thread).await.unwrap().unwrap();
        let (list,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_list_workspaces",&json!({}))).await;
        assert!(!error);
        let ws=&list["workspaces"][0]["workspace"];
        let (contacts,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_list_contacts",&json!({"workspace":ws}))).await;
        assert!(!error);
        for (n,relationship) in ["requester","neighbour"].iter().enumerate(){
            let target=&contacts["contacts"][n];
            assert_eq!(target["relationship"],*relationship);
            let data=json!({"workspace":ws,"contact":target["contact"],"text":"Share the public result"});
            let (sent,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_send_message",&data)).await;
            assert!(!error && sent["sent"]==true,"{}",sent["error"]);
            let calls=stub.messages.lock().unwrap();
            assert_eq!(calls[n].1["held"],id("run"));
            assert_eq!(calls[n].1["to"],if n==0{"requester"}else{"worker"});
            assert_eq!(calls[n].1["item"],if n==0{id("wrk")}else{neighbour.clone()});
        }
        stub.refused.store(409,SeqCst);
        let data=json!({"workspace":ws,"contact":contacts["contacts"][0]["contact"],"text":"Any progress?"});
        let (message,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_send_message",&data)).await;
        assert!(error);
        assert_eq!(message["error"],"limit_reached");
        // A limit after an uncertain write must reach this run too.
        stub.refused.store(503,SeqCst);
        let data=json!({"workspace":ws,"contact":contacts["contacts"][0]["contact"],"text":"Anything else?"});
        let (message,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_send_message",&data)).await;
        assert!(!error && message["status"]=="pending");
        stub.refused.store(409,SeqCst);
        db.collection::<Document>(crate::models::guild_link::COLLECTION_NAME)
            .update_one(doc!{"phase":"sending","conversation_id":&thread.id},doc!{"$currentDate":{"due_at":true}}).await.unwrap();
        for _ in 0..4 {
            let Some(job)=requester::acquire(db,&held.runtime_id).await.unwrap() else{break};
            Box::pin(requester::drive(&state,db,job,&driver)).await;
        }
        assert_eq!(driver.steers.load(SeqCst),1);
        assert_eq!(db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME)
            .count_documents(doc!{"conversation_id":&thread.id,"turn_id":&row.turn_id,"role":"event",
                "text":"Your message about “Example” could not be sent because the workspace reached its limit."}).await.unwrap(),1);
        assert_eq!(driver.guidance.lock().unwrap().as_slice(),
            ["The workspace limit refused this message or question. Continue the work without retrying it."]);
        assert_eq!(db.collection::<Document>(ACKS).count_documents(doc!{"conversation_id":&thread.id}).await.unwrap(),0);
        assert!(jobs(db).find_one(store::live(&row.id,row.epoch,row.generation)).await.unwrap().is_some());
        server.abort();
        db.drop().await.unwrap();
    })).await;
}

#[tokio::test]
async fn blocking_question_restarts_synthesis_only_from_an_answer_or_withdrawal() {
    use crate::handlers::assistant_team::execute_tool;
    for answered in [true, false] {
        registration::TEST_READY.scope((),Box::pin(async{
            let (state,_,stub,server)=guild::sync::tests::fixture().await;
            let db=&state.db;
            let (held,session)=ready(&state).await;
            let driver=Driver::default();
            let (row,thread)=start(&state,&driver,&held,&session).await;
            response(db,&thread).await;
            let chat=acks::chat_for_conversation(db,&thread).await.unwrap().unwrap();
            let (list,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_list_workspaces",&json!({}))).await;
            assert!(!error);
            let target=format!("agt_{:026}",2);
            let args=json!({"workspace":list["workspaces"][0]["workspace"],"agent_id":target,"text":"Which draft?","wait":true});
            let (reply,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_ask_agent",&args)).await;
            assert!(!error && reply["asked"]==true,"{}",reply["error"]);
            assert_eq!(stub.messages.lock().unwrap()[0].1["held"],id("run"));
            let result=engine::TurnResult{text:"Draft".into(),session_id:None,response_id:None,error:None};
            Box::pin(engine::finish_turn(db,&thread,&thread.credential_api_key_id,&Uuid::new_v4().to_string(),&result)).await.unwrap();
            let draft=store::owned(db,&row).await.unwrap();
            let step=async ||{
                let job=requester::acquire(db,&held.runtime_id).await.unwrap().unwrap();
                Box::pin(requester::drive(&state,db,job,&driver)).await;
            };
            step().await;
            assert!(draft.has_children && !Box::pin(requester::resume(&state,db,&draft,&driver)).await.unwrap());
            assert!(requester::acquire(db,&held.runtime_id).await.unwrap().is_none());
            let path=format!("/v1/workspaces/{}/asks/{}",id("wsp"),id("ask"));
            let mut snapshot=stub.ask_data.lock().unwrap()[&path].clone();
            let kind=if answered{"ask.answered"}else{"ask.canceled"};
            snapshot["revision"]=json!(2);
            snapshot["state"]=json!(if answered{"answered"}else{"canceled"});
            if answered{
                snapshot["answered_by"]=snapshot["to"].clone();
                snapshot["answer"]=json!({"kind":"question","text":"The second draft."});
            }
            stub.ask_data.lock().unwrap().insert(path,snapshot.clone());
            let event=json!({"id":id("ask"),"work_item_id":id("wrk"),"revision":2,"state":snapshot["state"],
              "kind":"question","from":party(),"to":snapshot["to"],"answered_by":snapshot["answered_by"]});
            push(&state,4,kind,event.clone()).await;
            push(&state,4,kind,event).await;
            step().await;
            assert!(Box::pin(requester::resume(&state,db,&draft,&driver)).await.unwrap());
            assert_eq!(driver.starts.load(SeqCst),2);
            assert!(driver.reports.lock().unwrap().last().unwrap().contains(if answered{"The second draft."}else{"canceled"}));
            server.abort();
            db.drop().await.unwrap();
        })).await;
    }
}

#[tokio::test]
async fn nonblocking_answer_racing_its_first_read_steers_only_the_asking_run() {
    use crate::handlers::assistant_team::execute_tool;
    registration::TEST_READY.scope((),Box::pin(async{
        let (state,_,stub,server)=guild::sync::tests::fixture().await;
        let db=&state.db;
        let (held,session)=ready(&state).await;
        let driver=Driver::default();
        let (row,thread)=start(&state,&driver,&held,&session).await;
        response(db,&thread).await;
        let chat=acks::chat_for_conversation(db,&thread).await.unwrap().unwrap();
        let (list,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_list_workspaces",&json!({}))).await;
        assert!(!error);
        let target=format!("agt_{:026}",2);
        let args=json!({"workspace":list["workspaces"][0]["workspace"],"agent_id":target,"text":"Which draft?","wait":false});
        let (reply,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_ask_agent",&args)).await;
        assert!(!error && reply["asked"]==true,"{}",reply["error"]);
        let path=format!("/v1/workspaces/{}/asks/{}",id("wsp"),id("ask"));
        let mut snapshot=stub.ask_data.lock().unwrap()[&path].clone();
        snapshot["revision"]=json!(2);
        snapshot["state"]=json!("answered");
        snapshot["answered_by"]=snapshot["to"].clone();
        snapshot["answer"]=json!({"kind":"question","text":"Use draft number three."});
        stub.ask_data.lock().unwrap().insert(path,snapshot.clone());
        let event=json!({"id":id("ask"),"work_item_id":id("wrk"),"revision":2,"state":"answered",
          "kind":"question","from":party(),"to":snapshot["to"],"answered_by":snapshot["answered_by"]});
        for sequence in [4,4,5] {
            push(&state,sequence,"ask.answered",event.clone()).await;
            for _ in 0..5 {
                let Some(job)=requester::acquire(db,&held.runtime_id).await.unwrap() else{break};
                Box::pin(requester::drive(&state,db,job,&driver)).await;
            }
        }
        assert_eq!(driver.steers.load(SeqCst),1);
        assert_eq!(driver.starts.load(SeqCst),1);
        assert!(!store::owned(db,&row).await.unwrap().has_children);
        let messages=db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME);
        assert_eq!(messages.count_documents(doc!{"conversation_id":&thread.id,"turn_id":row.turn_id,"role":"event",
            "text":{"$regex":"Use draft number three"}}).await.unwrap(),1);
        server.abort();
        db.drop().await.unwrap();
    })).await;
}
