use super::*;
use crate::models::assistant_acknowledgement::{AssistantAcknowledgement, COLLECTION_NAME as ACKS};
use crate::services::assistant_action_cards;
use acks::{ActionFacts, Gate, OwnerActionClass::*};

pub(super) async fn mode(db: &Database, agent: &str, value: &str) {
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

pub(super) async fn ask(
    state: &AppState,
    thread: &AssistantConversation,
) -> AssistantAcknowledgement {
    ask_for(state, thread, "fixture").await
}

pub(super) async fn ask_for(
    state: &AppState,
    thread: &AssistantConversation,
    service: &str,
) -> AssistantAcknowledgement {
    request_review(state, thread, service, None).await
}

pub(super) async fn ask_connection(
    state: &AppState,
    thread: &AssistantConversation,
) -> AssistantAcknowledgement {
    let binding = crate::services::assistant_service_execution::workspace_connection(
        &state.db,
        &thread.user_id,
        "first",
    )
    .await
    .unwrap()
    .unwrap();
    request_review(state, thread, "first", Some(binding)).await
}

async fn request_review(
    state: &AppState,
    thread: &AssistantConversation,
    service: &str,
    binding: Option<String>,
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
    let call = if chat
        .org_agent_access
        .as_ref()
        .is_some_and(|a| a.workspace().is_some())
    {
        authorization::reviews::bind(
            state,
            &chat,
            call,
            json!({"name":TOOL,"arguments":args}),
            None,
        )
        .await
        .unwrap()
    } else {
        call
    };
    let result = authorization::CALL
        .scope(
            call,
            Box::pin(async {
                if let Some(binding) = binding {
                    let details = json!({
                        "connection_id":service, "execution_binding":binding,
                        "operation":{"method":"POST","path":"/settings","endpoint_id":"set"}
                    });
                    authorization::reviews::service_card(
                        &chat,
                        &details,
                        Some((br#"{"enabled":false}"#, Some("application/json"))),
                        Box::pin(acks::confirm_action(
                            db,
                            &chat,
                            "nyxid.service_execution",
                            &details,
                            &need,
                            "Disable service",
                        )),
                    )
                    .await
                } else {
                    Box::pin(acks::confirm_action(
                        db,
                        &chat,
                        TOOL,
                        &args,
                        &need,
                        "Disable service",
                    ))
                    .await
                }
            }),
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
    let original = acks::chat_for_conversation(db, &thread)
        .await
        .unwrap()
        .unwrap();
    let root = authorization::program_source(db, &original)
        .await
        .unwrap()
        .unwrap();
    let card = ask(&state, &thread).await;
    assert_eq!(
        authorization::program_card(db, &original)
            .await
            .unwrap()
            .as_ref(),
        Some(&card.id)
    );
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
        *stub.owner_display.lock().unwrap() = Some("Another member".into());
        Box::pin(approval_links(&state, &row, true)).await;
        let cards = db.collection::<Document>(ACKS);
        cards
            .update_one(
                doc! {"_id":&card.id},
                doc! {"$set":{"expires_at":DateTime::now()}},
            )
            .await
            .unwrap();
        Box::pin(approval_links(&state, &row, false)).await;
        cards
            .update_one(
                doc! {"_id":&card.id},
                doc! {"$set":{"expires_at":DateTime::from_chrono(card.expires_at)}},
            )
            .await
            .unwrap();
        decide().await.unwrap();
        Box::pin(approval_links(&state, &row, false)).await;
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
    assert_eq!(
        authorization::program_source(db, &chat).await.unwrap(),
        Some(root)
    );
    assert_eq!(
        authorization::program_card(db, &chat)
            .await
            .unwrap()
            .as_ref(),
        (allow && !expire).then_some(&card.id)
    );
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
        assert_eq!(authorization::program_card(db, &chat).await.unwrap(), None);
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

async fn approval_links(state: &AppState, row: &Run, open: bool) {
    use guild::capacity::{Surface, annotate};
    let mut item = work();
    item["status"] = json!("waiting");
    item["waiting_for"] = json!({"type":"authorization","reason":"Waiting for you"});
    let mut department = item.clone();
    department["assignee"] = json!({"type":"department","id":id("dep")});
    let mut wrong = item.clone();
    wrong["assignee"]["id"] = json!(format!("agt_{:026}", 2));
    for (page, matches) in [(item, true), (department, true), (wrong, false)] {
        for viewer in [Some(row.user_id.as_str()), Some("other"), None] {
            let mine = open && matches && viewer == Some(row.user_id.as_str());
            let mut one = page.clone();
            let mut list = json!({"items":[page.clone()]});
            let mut tree = list.clone();
            tree["items"][0]
                .as_object_mut()
                .unwrap()
                .remove("waiting_for");
            tree["items"][0]["holder"] = party();
            let mut facts = list.clone();
            Box::pin(annotate(
                state,
                &row.workspace_id,
                viewer,
                Surface::Facts,
                &mut facts,
            ))
            .await
            .unwrap();
            assert_eq!(facts, list);
            Box::pin(annotate(
                state,
                &row.workspace_id,
                viewer,
                Surface::Item,
                &mut one,
            ))
            .await
            .unwrap();
            for page in [&mut list, &mut tree] {
                Box::pin(annotate(
                    state,
                    &row.workspace_id,
                    viewer,
                    Surface::Items,
                    page,
                ))
                .await
                .unwrap();
            }
            for result in [&one, &list["items"][0], &tree["items"][0]] {
                if open && matches && viewer == Some("other") {
                    assert_eq!(result["approval_owner"], "Test");
                } else {
                    assert!(result.get("approval_owner").is_none());
                }
                if mine {
                    assert_eq!(
                        result["approval_review"],
                        json!({"conversation":row.conversation_id,"card":row.card})
                    );
                    assert_eq!(result["approval_agent"], row.remote_id);
                } else {
                    assert!(result.get("approval_review").is_none());
                    assert!(result.get("approval_agent").is_none());
                    assert!(!result.to_string().contains(row.card.as_ref().unwrap()));
                    assert!(
                        !result
                            .to_string()
                            .contains(row.conversation_id.as_ref().unwrap())
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn workspace_card_history_omits_execution_reset_and_transcript() {
    use axum::extract::{Path, Query, State};
    let check = async {
        let (state, owner, _, server) = guild::sync::tests::fixture().await;
        let db = &state.db;
        let (held, session) = ready(&state).await;
        mode(db, &held.agent_id, "ask_every_time").await;
        let (_, thread) = start(&state, &Driver::default(), &held, &session).await;
        response(db, &thread).await;
        let card = ask(&state, &thread).await;
        let threads =
            db.collection::<Document>(crate::models::assistant_conversation::COLLECTION_NAME);
        let reset = doc! {"context_reset_at":DateTime::now(),"context_reset_reason":"turn_failed"};
        threads
            .update_one(doc! {"_id":&thread.id}, doc! {"$set":reset})
            .await
            .unwrap();
        let query = serde_json::from_value(json!({"card":card.id})).unwrap();
        let response = Box::pin(crate::handlers::assistant_nyxagent::history(
            State(state.clone()),
            crate::test_utils::test_auth_user(&owner),
            Path(thread.id.clone()),
            Query(query),
        ))
        .await
        .unwrap();
        let body = serde_json::to_value(response.0).unwrap();
        assert_eq!(body["messages"], json!([]));
        assert_eq!(body["acknowledgements"][0]["id"], card.id);
        assert_eq!(body["conversation"]["workspace_review"], true);
        assert_eq!(body["conversation"]["agent"]["id"], held.agent_id);
        assert!(
            body["conversation"]["agent"]["name"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
        assert_eq!(
            body["acknowledgements"][0]["workspace_arguments"]
                .as_str()
                .unwrap(),
            serde_json::to_string_pretty(&json!({"service_id":"fixture","enabled":false})).unwrap()
        );
        assert!(body["conversation"]["context_reset_at"].is_null());
        assert!(body["conversation"]["context_reset_reason"].is_null());
        assert_eq!(
            threads
                .count_documents(doc! {"_id":&thread.id,"context_reset_reason":"turn_failed"})
                .await
                .unwrap(),
            1
        );
        server.abort();
        db.drop().await.unwrap();
    };
    registration::TEST_READY.scope((), Box::pin(check)).await;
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

pub(super) async fn finish_model(db: &Database, thread: &AssistantConversation, text: &str) {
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
        (
            r#"{"nyxid_work":"blocked","reason":"Check the nyxid_ag_ prefix and password: handling."}"#,
            Some("Check the nyxid_ag_ prefix and password: handling."),
        ),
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
                    // Cover both kinds of evidence with the same blocked reason.
                    let search = reply != plain.as_str();
                    let turn = row.turn_id.as_deref().unwrap();
                    let activity = engine::activity_started_for_turn(
                        db,
                        &row.user_id,
                        &thread.id,
                        turn,
                        if search { "nyx__search_tools" } else { "tool" },
                    )
                    .await
                    .unwrap()
                    .unwrap();
                    engine::activity_finished_for_turn(
                        db,
                        &row.user_id,
                        &thread.id,
                        turn,
                        &activity,
                        search,
                        None,
                    )
                    .await
                    .unwrap();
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
    registration::TEST_READY
        .scope((), Box::pin(child_decision(None)))
        .await
}

#[tokio::test]
async fn organization_question_keeps_its_approved_selection_across_publication_and_credit_wait() {
    registration::TEST_READY
        .scope((), Box::pin(organization_question()))
        .await;
}

async fn organization_question() {
    use crate::{
        handlers::assistant_team::execute_tool, models::credits::Credits, services::billing,
    };
    use authorization::reviews;
    const ASK: &str = "nyxid__guild_ask_person";
    let (state, org, stub, server) = organization::fixture().await;
    let db = &state.db;
    let admin = crate::test_utils::test_auth_user(
        &guild::sync::tests::reviewer(db, &stub, &org, "admin").await,
    );
    let (row, chat, workspace) = Box::pin(rounds::coordinator_chat(&state)).await;
    let thread = engine::get(db, &org, &chat.conversation_id).await.unwrap();
    let ask = async |chat: &acks::ChatAuthority, args: &Value| {
        let (identity, card, payload) =
            workspace_call(&json!({"name":ASK,"arguments":args})).unwrap();
        let call = authorization::dispatch(db, chat, identity, card.as_deref())
            .await
            .unwrap()
            .with_arguments(&state, payload.clone());
        let call = Box::pin(reviews::bind(&state, chat, call, payload, card.as_deref()))
            .await
            .unwrap();
        authorization::CALL
            .scope(call, Box::pin(execute_tool(&state, chat, ASK, args)))
            .await
    };
    let args = json!({"workspace":workspace, "text":"Which branch should we use?"});
    let (reply, _) = Box::pin(ask(&chat, &args)).await;
    assert_eq!(reply["error"], "acknowledgement_required", "{reply}");
    finish_model(db, &thread, "Waiting for approval").await;
    let waiting = store::owned(db, &row).await.unwrap();
    let card = waiting.card.as_deref().unwrap();
    Box::pin(remote::settle(
        &state,
        db,
        &waiting,
        Some(authorization::WAIT),
    ))
    .await
    .unwrap();

    let publish = async |generation: i64, tools: &str| {
        guild::organization::configure(&row.runtime_id);
        let policy = registration::get(db, &admin, &row.agent_id)
            .await
            .unwrap()
            .organization
            .unwrap();
        let choice = serde_json::from_value(
            json!({"workspace_id":row.workspace_id, "generation":generation,
            "tools":tools, "access":"workspace", "organization":{"version":policy.version,
            "mode":"ask_every_time","confirm_publication":true,"confirm_restricted_chat":true}}),
        )
        .unwrap();
        Box::pin(registration::update(
            &state,
            &admin,
            &row.agent_id,
            Some(choice),
        ))
        .await
        .unwrap();
        assert!(guild::sync::one(&state, &row.runtime_id).await.unwrap());
    };
    Box::pin(publish(row.generation, "read_and_create")).await;
    let cards = db.collection::<AssistantAcknowledgement>(ACKS);
    assert_eq!(
        cards
            .find_one(doc! {"_id":card})
            .await
            .unwrap()
            .unwrap()
            .status,
        "pending"
    );
    let details = Box::pin(reviews::details(&state, &admin, card))
        .await
        .unwrap();
    Box::pin(reviews::decide(
        &state,
        &admin,
        card,
        reviews::Answer {
            version: details.version,
            allow: true,
        },
    ))
    .await
    .unwrap();

    let resume = async |fence: usize| {
        Box::pin(authorization::resume(&state, db, &acquire(&state).await))
            .await
            .unwrap();
        reoffer(&state, &stub, fence as u64, fence).await;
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
        let session = remote::Session::resume(&state, db, &next)
            .await
            .unwrap()
            .unwrap();
        let (run, thread) = Box::pin(start(&state, &Driver::default(), &next, &session)).await;
        response(db, &thread).await;
        (run, thread)
    };
    let (approved, thread) = Box::pin(resume(2)).await;
    assert_eq!(approved.generation, row.generation + 1);
    let ctx = organization::priced(db, &thread, 0).await;
    assert!(matches!(
        Box::pin(billing::workspace_reserve(db, &ctx)).await,
        Err(AppError::InsufficientCredits)
    ));
    let parked = store::owned(db, &approved).await.unwrap();
    Box::pin(remote::settle(
        &state,
        db,
        &parked,
        Some(authorization::WAIT),
    ))
    .await
    .unwrap();
    Box::pin(publish(approved.generation, "off")).await;
    assert_eq!(
        cards
            .find_one(doc! {"_id":card})
            .await
            .unwrap()
            .unwrap()
            .status,
        "allowed"
    );
    db.collection::<Document>("billing_wallet")
        .update_one(
            doc! {"owner_id":&org},
            doc! {"$set":{"balance_credits":Credits::from_whole(10_000_000)}},
        )
        .await
        .unwrap();
    assert!(guild::credit::signal(db, Some(&org)).await.unwrap());
    let (resumed, thread) = Box::pin(resume(3)).await;
    assert_eq!(resumed.generation, row.generation + 2);
    let restored = Box::pin(fresh_model(&state, &thread)).await;
    assert_eq!(restored["arguments"]["workspace"], workspace);
    assert_eq!(restored["arguments"]["acknowledgement_id"], card);
    let chat = acks::chat_for_conversation(db, &thread)
        .await
        .unwrap()
        .unwrap();
    let mut item = work();
    item["run_id"] = json!(resumed.run_id);
    item["fence"] = json!(resumed.fence);
    *stub.returned.lock().unwrap() = Some(item);
    let (reply, error) = Box::pin(ask(&chat, &restored["arguments"])).await;
    assert!(!error && reply["pending"] == true, "{reply}");
    finish_model(db, &thread, "Waiting for the answer").await;
    let pending = store::owned(db, &resumed).await.unwrap();
    Box::pin(remote::settle(
        &state,
        db,
        &pending,
        Some(authorization::WAIT),
    ))
    .await
    .unwrap();
    assert_eq!(stub.messages.lock().unwrap().len(), 1);
    assert_eq!(stub.messages.lock().unwrap()[0].1["text"], args["text"]);
    server.abort();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn organization_child_decision_keeps_the_held_workspace_and_execution_user() {
    for reviewer in [("admin", true), ("member", true), ("member", false)] {
        registration::TEST_READY
            .scope((), Box::pin(child_decision(Some(reviewer))))
            .await;
    }
}

async fn child_decision(reviewer: Option<(&str, bool)>) {
    use crate::handlers::assistant_team::execute_tool;
    use authorization::reviews;
    use requester::goals;
    const CREATE: &str = "nyxid__guild_create_work";
    let (state, owner, stub, server) = if reviewer.is_some() {
        organization::fixture().await
    } else {
        guild::sync::tests::fixture().await
    };
    let db = &state.db;
    let actor = if let Some((role, _)) = reviewer {
        let requester = format!("agt_{:026}", 3);
        *stub.creator.lock().unwrap() = Some(json!({"type":"agent","id":requester}));
        // An unavailable profile still leaves the held requester contact usable.
        stub.ask_data.lock().unwrap().insert(
            format!("/v1/workspaces/{}/agents/{requester}", id("wsp")),
            json!({}),
        );
        stub.open_target.store(true, SeqCst);
        stub.organization_target.store(true, SeqCst);
        Some(crate::test_utils::test_auth_user(
            &guild::sync::tests::reviewer(db, &stub, &owner, role).await,
        ))
    } else {
        None
    };
    let prior = discussion::note(&id("wrk"), 1, "Before permission");
    stub.discussion.briefing.lock().unwrap().push(prior.clone());
    stub.discussion.items.lock().unwrap().push(prior);
    let (held, session) = ready(&state).await;
    if actor.is_none() {
        mode(db, &held.agent_id, "ask_every_time").await;
    }
    let driver = Driver::default();
    let (row, thread) = start(&state, &driver, &held, &session).await;
    assert!(driver.reports.lock().unwrap()[0].contains("Before permission"));
    response(db, &thread).await;
    let chat = acks::chat_for_conversation(db, &thread)
        .await
        .unwrap()
        .unwrap();
    let (data, error) = Box::pin(execute_tool(
        &state,
        &chat,
        "nyxid__guild_list_workspaces",
        &json!({}),
    ))
    .await;
    assert!(!error, "{}", data["error"]);
    if actor.is_some() {
        Box::pin(questions_before_review(
            &state,
            &chat,
            &stub,
            &row,
            &data["workspaces"][0]["workspace"],
        ))
        .await;
    }
    let predecessor = super::delegation::sibling(&stub, 8, "working");
    let earliest = Utc::now() + chrono::TimeDelta::hours(2);
    let due = earliest + chrono::TimeDelta::hours(1);
    let args = json!({"workspace":data["workspaces"][0]["workspace"],"agent_id":format!("agt_{:026}",2),
            "predecessor":"T-8","not_before":earliest,"due_at":due,"max_attempts":1,"max_returns":0,
            "title":"Compare","goal":"Compare \"both\" options\n再比較一次。"});
    let (identity, _, payload) = workspace_call(&json!({
        "name":"nyx__call_tool","arguments":{"tool_name":CREATE,"arguments_json":args.to_string()}
    }))
    .unwrap();
    let call = authorization::dispatch(db, &chat, identity.clone(), None)
        .await
        .unwrap()
        .with_arguments(&state, payload.clone());
    let call = if actor.is_some() {
        Box::pin(reviews::bind(&state, &chat, call, payload, None))
            .await
            .unwrap()
    } else {
        call
    };
    let (reply, error) = authorization::CALL
        .scope(call, Box::pin(execute_tool(&state, &chat, CREATE, &args)))
        .await;
    assert!(error);
    assert_eq!(reply["error"], "acknowledgement_required");
    let card = db
        .collection::<AssistantAcknowledgement>(ACKS)
        .find_one(doc! {"conversation_id":&thread.id,"status":"pending"})
        .await
        .unwrap()
        .unwrap();
    for detail in [
        "T-8",
        "Earliest start",
        "Deadline",
        "Attempts: 1",
        "Returns: 0",
    ] {
        assert!(card.summary.contains(detail), "{}", card.summary);
    }
    assert!(stub.created.lock().unwrap().is_empty());
    Box::pin(finish_model(db, &thread, "Waiting")).await;
    let row = store::owned(db, &row).await.unwrap();
    Box::pin(remote::settle(&state, db, &row, Some(authorization::WAIT)))
        .await
        .unwrap();
    assert_eq!(card.user_id, owner);
    assert_eq!(
        card.continuation_receipt_id.as_deref(),
        Some(row.id.as_str())
    );
    assert!(card.workspace_origin.is_none());
    let allow = reviewer.is_none_or(|(_, allow)| allow);
    if let Some(actor) = &actor {
        assert_ne!(actor.user_id.to_string(), owner);
        // A second publication for this same specialist must stay out of scope.
        let mut second = registration::current(db, &owner, &row.agent_id, &row.workspace_id)
            .await
            .unwrap()
            .unwrap();
        second.id = Uuid::new_v4().to_string();
        second.workspace_id = format!("wsp_{:026}", 2);
        second.organization.as_mut().unwrap().publication_id = Some(Uuid::new_v4().to_string());
        db.collection::<Share>(guild_share::COLLECTION_NAME)
            .insert_one(second)
            .await
            .unwrap();
        let details = Box::pin(reviews::details(&state, actor, &card.id))
            .await
            .unwrap();
        Box::pin(reviews::decide(
            &state,
            actor,
            &card.id,
            reviews::Answer {
                version: details.version,
                allow,
            },
        ))
        .await
        .unwrap();
        let decided = db
            .collection::<AssistantAcknowledgement>(ACKS)
            .find_one(doc! {"_id":&card.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(decided.decided_by.as_deref(), Some("user"));
        assert_eq!(decided.user_id, owner);
        assert!(decided.workspace_origin.is_none());
    } else {
        super::saves::save(&state, &row, "owner").await;
        guild::sync::one(&state, &row.runtime_id).await.unwrap();
        Box::pin(acks::decide(
            db,
            &thread.user_id,
            &thread.id,
            &card.id,
            true,
        ))
        .await
        .unwrap();
    }
    drop(args);
    stub.discussion
        .items
        .lock()
        .unwrap()
        .push(discussion::note(&held.item, 2, "While paused"));
    drop(driver);
    let driver = Driver::default();
    Box::pin(authorization::resume(&state, db, &acquire(&state).await))
        .await
        .unwrap();
    scenarios::reoffer(&state, &stub, 3, 2).await;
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
    let session = remote::Session::resume(&state, db, &next)
        .await
        .unwrap()
        .unwrap();
    if !allow {
        *stub.fail_read.lock().unwrap() = Some(("/comments".into(), 503));
    }
    let (next, thread) = start(&state, &driver, &next, &session).await;
    if !allow {
        assert!(driver.reports.lock().unwrap()[0].contains("discussion could not be read"));
        assert_eq!(next.comment_heads[0].admitted, Some(id("cmt")));
        assert_eq!(driver.starts.load(SeqCst), 1);
    } else {
        assert!(driver.reports.lock().unwrap()[0].contains("While paused"));
    }
    assert!(!driver.reports.lock().unwrap()[0].contains("Before permission"));
    response(db, &thread).await;
    assert!(Box::pin(goals::visible(db, &chat)).await.is_err());
    let mut parent = work();
    parent["run_id"] = json!(next.run_id);
    parent["fence"] = json!(next.fence);
    if let Some(creator) = stub.creator.lock().unwrap().clone() {
        parent["created_by"] = creator;
    }
    *stub.returned.lock().unwrap() = Some(parent);
    let chat = acks::chat_for_conversation(db, &thread)
        .await
        .unwrap()
        .unwrap();
    assert!(
        thread
            .active_turn
            .as_ref()
            .unwrap()
            .restart_admission
            .is_none()
    );
    assert!(
        !thread
            .active_turn
            .as_ref()
            .unwrap()
            .note
            .as_ref()
            .unwrap()
            .contains("再比較")
    );
    assert!(!driver.reports.lock().unwrap()[0].contains("再比較"));
    assert!(
        !stub.finishes.lock().unwrap()[0]
            .1
            .to_string()
            .contains("再比較")
    );
    if actor.is_some() {
        assert_eq!(chat.user_id, owner);
        assert_ne!(chat.api_key_id, card.api_key_id);
        assert!(
            matches!(&chat.guild, Some(guild::Authority::Worker(m)) if m.run_id==next.id && !m.owner_kind.is_person())
        );
        let exact = goals::decision::Action {
            id: &card.id,
            tool: card.tool_name.as_deref().unwrap(),
            digest: card.arguments_digest.as_deref().unwrap(),
        };
        for action in [None, Some(exact)] {
            assert!(
                Box::pin(goals::decision::capture(db, &chat, &thread, action))
                    .await
                    .is_none()
            );
        }
        Box::pin(answers_after_review(&state, &stub, &next, &driver)).await;
        Box::pin(resumed_tools(
            &state,
            &chat,
            &stub,
            &next,
            &data["workspaces"][0]["workspace"],
        ))
        .await;
    }
    if !allow {
        assert!(
            authorization::dispatch(db, &chat, identity, None)
                .await
                .is_err()
        );
        assert!(stub.created.lock().unwrap().is_empty());
        server.abort();
        db.drop().await.unwrap();
        return;
    }
    let restored = Box::pin(fresh_model(&state, &thread)).await;
    let (identity, handle, payload) = workspace_call(&restored).unwrap();
    let args = restored["arguments"].clone();
    assert_eq!(restored["name"], CREATE);
    assert_eq!(handle.as_deref(), Some(card.id.as_str()));
    assert_eq!(args["goal"], "Compare \"both\" options\n再比較一次。");
    let call = authorization::dispatch(db, &chat, identity, Some(&card.id))
        .await
        .unwrap()
        .with_arguments(&state, payload.clone());
    let call = if actor.is_some() {
        Box::pin(reviews::bind(&state, &chat, call, payload, Some(&card.id)))
            .await
            .unwrap()
    } else {
        call
    };
    let (reply, error) = authorization::CALL
        .scope(call, Box::pin(execute_tool(&state, &chat, CREATE, &args)))
        .await;
    assert!(!error, "{} {}", reply["error"], reply["message"]);
    assert_eq!(reply["created"], true);
    let link = db
        .collection::<crate::models::guild_link::Link>(crate::models::guild_link::COLLECTION_NAME)
        .find_one(doc! {"child_card":true})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(link.owner_kind, next.owner_kind);
    assert!(link.follows_id.is_none());
    let parent = link.parent.unwrap();
    assert_eq!(parent.run, next.id);
    assert_eq!(parent.item, next.item);
    assert_eq!(
        stub.created.lock().unwrap()[0].1["blocked_by"],
        json!([predecessor])
    );
    assert_eq!(stub.created.lock().unwrap().len(), 1);
    assert_eq!(
        jobs(db)
            .count_documents(doc! {"pending_arguments":{"$type":"binData"}})
            .await
            .unwrap(),
        0
    );
    assert!(
        authorization::model_note(&state, &thread)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !Box::pin(acks::consume_action(db, &chat, &card.id, CREATE, &args))
            .await
            .unwrap()
    );
    server.abort();
    db.drop().await.unwrap();
}

async fn questions_before_review(
    state: &AppState,
    chat: &acks::ChatAuthority,
    stub: &Remote,
    row: &Run,
    workspace: &Value,
) {
    use requester::goals;
    // Seed a previously issued question at the dispatch boundary. Its answer
    // is still outstanding when the separate child request needs a decision.
    for (status, text) in [(0, "Which report?"), (503, "Which section?")] {
        stub.refused.store(status, SeqCst);
        let question = json!({"workspace":workspace,
                "agent_id":format!("agt_{:026}",2),"text":text,"wait":false});
        let prepared = Box::pin(goals::prepare(state, chat, goals::ASK, &question))
            .await
            .unwrap();
        let (sent, error) = Box::pin(prepared.execute(state, chat, goals::ASK, &question, false))
            .await
            .unwrap();
        assert!(!error, "{sent}");
        if status == 0 {
            assert_eq!(sent["asked"], true);
        } else {
            assert_eq!(sent["status"], "pending");
        }
    }
    assert_eq!(
        stub.messages.lock().unwrap()[0].1["held"],
        json!(row.run_id)
    );
}

async fn answers_after_review(state: &AppState, stub: &Remote, next: &Run, driver: &Driver) {
    let db = &state.db;
    assert!(!next.has_children);
    let path = format!("/v1/workspaces/{}/asks/{}", id("wsp"), id("ask"));
    {
        let mut asks = stub.ask_data.lock().unwrap();
        let answer = asks.get_mut(&path).unwrap();
        answer["revision"] = json!(2);
        answer["state"] = json!("answered");
        answer["answered_by"] = answer["to"].clone();
        answer["answer"] = json!({"kind":"question","text":"The latest one."});
    }
    let links = db.collection::<Document>(crate::models::guild_link::COLLECTION_NAME);
    let pending = doc! {"parent.run":&next.id,"phase":"sending"};
    assert_eq!(
        links
            .update_one(pending.clone(), doc! {"$currentDate":{"due_at":true}})
            .await
            .unwrap()
            .matched_count,
        1
    );
    for _ in 0..4 {
        let Some(job) = requester::acquire(db, &next.runtime_id).await.unwrap() else {
            break;
        };
        Box::pin(requester::drive(state, db, job, driver)).await;
    }
    assert_eq!(links.count_documents(pending).await.unwrap(), 0);
    assert_eq!(stub.messages.lock().unwrap().len(), 2);
    assert_eq!(driver.steers.load(SeqCst), 1);
    assert_eq!(driver.starts.load(SeqCst), 1);
    assert!(driver.guidance.lock().unwrap()[0].contains("The latest one."));
}

async fn resumed_tools(
    state: &AppState,
    chat: &acks::ChatAuthority,
    stub: &Remote,
    next: &Run,
    workspace: &Value,
) {
    use crate::handlers::assistant_team::execute_tool;
    use requester::goals;
    let db = &state.db;
    let mut invalid = chat.clone();
    invalid.org_agent_access = None;
    assert!(Box::pin(goals::visible(db, &invalid)).await.is_err());
    let mut invalid = chat.clone();
    invalid.guild = Some(guild::Authority::Report);
    assert!(Box::pin(goals::visible(db, &invalid)).await.is_err());
    let (list, error) = Box::pin(execute_tool(
        state,
        chat,
        "nyxid__guild_list_workspaces",
        &json!({}),
    ))
    .await;
    assert!(!error, "{}", list["error"]);
    assert_eq!(list["workspaces"].as_array().unwrap().len(), 1);
    assert_eq!(&list["workspaces"][0]["workspace"], workspace);
    assert_eq!(list["workspaces"][0]["can_start_goal"], false);
    let selection = json!({"workspace":list["workspaces"][0]["workspace"]});
    let (contacts, error) = Box::pin(execute_tool(
        state,
        chat,
        "nyxid__guild_list_contacts",
        &selection,
    ))
    .await;
    assert!(!error, "{contacts}");
    assert_eq!(contacts["contacts"][0]["relationship"], "requester");
    let message = json!({"workspace":selection["workspace"],
            "contact":contacts["contacts"][0]["contact"],"text":"Checking the report"});
    let (reply, error) = Box::pin(execute_tool(
        state,
        chat,
        "nyxid__guild_send_message",
        &message,
    ))
    .await;
    assert!(!error && reply["sent"] == true, "{reply}");
    assert_eq!(
        stub.messages.lock().unwrap()[2].1["held"],
        json!(next.run_id)
    );
}

#[tokio::test]
async fn omitted_results_are_read_in_full_only_for_a_direct_dependency() {
    registration::TEST_READY.scope((),Box::pin(async{
        use crate::handlers::assistant_team::execute_tool;
        let (state,_,stub,server)=guild::sync::tests::fixture().await;
        let db=&state.db;
        let source=format!("wrk_{:026}",2);
        let mut item=work();
        item["blocked_by"]=json!([source]);
        *stub.returned.lock().unwrap()=Some(item);
        *stub.related.lock().unwrap()=vec![json!({"work_item_id":source,"key":"T-2","title":"Related","status":"completed","result_left_out":true})];
        let mut related=work();
        let result=json!({"summary":"Report","output":{"lines":"一\"\n".repeat(4000)}});
        related["id"]=json!(source);
        related["result"]=result.clone();
        stub.ask_data.lock().unwrap().insert(format!("/v1/workspaces/{}/work-items/{source}",id("wsp")),related);
        let (held,session)=ready(&state).await;
        let driver=Driver::default();
        let (_,thread)=start(&state,&driver,&held,&session).await;
        assert!(driver.reports.lock().unwrap()[0].contains("result_offset"));
        response(db,&thread).await;
        let chat=acks::chat_for_conversation(db,&thread).await.unwrap().unwrap();
        let (list,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_list_workspaces",&json!({}))).await;
        assert!(!error);
        let mut args=json!({"workspace":list["workspaces"][0]["workspace"],"item":source,"result_offset":0});
        let mut all=String::new();
        for _ in 0..16{
            let (page,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_get_work",&args)).await;
            assert!(!error && page.to_string().len()<=16384);
            all.push_str(page["result_json"].as_str().unwrap());
            if page["next_result_offset"].is_null(){break;}
            args["result_offset"]=page["next_result_offset"].clone();
        }
        assert_ne!(args["result_offset"],0);
        assert_eq!(serde_json::from_str::<Value>(&all).unwrap(),result);
        *stub.returned.lock().unwrap()=Some(work());
        assert!(Box::pin(execute_tool(&state,&chat,"nyxid__guild_get_work",&args)).await.1);
        server.abort();
        db.drop().await.unwrap();
    })).await
}

#[tokio::test]
async fn ask_every_time_held_messages_bind_neighbours_and_parent_without_a_card_or_run_loss() {
    registration::TEST_READY.scope((),Box::pin(async{
        use crate::handlers::assistant_team::execute_tool;
        let (state,_,stub,server)=guild::sync::tests::fixture().await;
        let db=&state.db;
        let parent=format!("wrk_{:026}",3);
        let neighbour=format!("wrk_{:026}",2);
        *stub.ancestor.lock().unwrap()=Some(Value::Null);
        *stub.parent.lock().unwrap()=Some(parent.clone());
        let mut item=work();
        item["parent_id"]=json!(parent);
        item["created_by"]=json!({"type":"agent","id":format!("agt_{:026}",2)});
        *stub.creator.lock().unwrap()=Some(item["created_by"].clone());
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
        let reads=stub.contact_reads.load(SeqCst);
        let (contacts,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_list_contacts",&json!({"workspace":ws}))).await;
        assert!(!error);
        assert_eq!(contacts["contacts"][0]["name"],"agent");
        assert_eq!(stub.contact_reads.load(SeqCst),reads+1);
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
        stub.named_limit.store(true,SeqCst);
        let data=json!({"workspace":ws,"contact":contacts["contacts"][0]["contact"],"text":"Any progress?"});
        let (message,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_send_message",&data)).await;
        assert!(error);
        assert_eq!(message["error"],"limit_reached");
        assert_eq!(message["message"],"Agents have sent all the messages allowed for this goal.");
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
    for (answered, on_topic) in [(true, false), (true, true), (false, false)] {
        registration::TEST_READY.scope((),Box::pin(async{
            let (state,_,stub,server)=guild::sync::tests::fixture().await;
            let db=&state.db;
            stub.discussion.linked.store(on_topic,SeqCst);
            let item=if on_topic {discussion::topic()}else{id("wrk")};
            stub.discussion.items.lock().unwrap().push(discussion::note(&item,1,"Pickup at 09:00"));
            let (held,session)=ready(&state).await;
            let driver=Driver::default();
            push(&state,2,"comment.created",json!({"id":id("cmt"),"work_item_id":item,"author":{"type":"member","id":id("mem")},"mentions":[]})).await;
            let (row,thread)=start(&state,&driver,&held,&session).await;
            assert!(driver.reports.lock().unwrap()[0].contains("09:00"));
            response(db,&thread).await;
            let chat=acks::chat_for_conversation(db,&thread).await.unwrap().unwrap();
            let (list,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_list_workspaces",&json!({}))).await;
            assert!(!error);
            let target=format!("agt_{:026}",2);
            let args=json!({"workspace":list["workspaces"][0]["workspace"],"agent_id":target,"text":"Which draft for pickup at 09:00?","wait":true});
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
            let mut parked=super::super::parents::Wait::new(&draft,Some(session.clone()));
            assert!(matches!(parked.check(&state,db).await.unwrap(),super::super::parents::Step::Sleep));
            assert!(draft.has_children && !Box::pin(requester::resume(&state,db,&draft,&driver,None)).await.unwrap());
            assert!(requester::acquire(db,&held.runtime_id).await.unwrap().is_none());
            stub.discussion.items.lock().unwrap().push(discussion::note(&item,2,"The pickup is at 11:00"));
            push(&state,3,"comment.created",json!({"id":format!("cmt_{:026}",2),"work_item_id":item,"author":{"type":"member","id":id("mem")},"mentions":[]})).await;
            assert!(matches!(parked.check(&state,db).await.unwrap(),super::super::parents::Step::Sleep));
            assert!(Box::pin(check_result(&state,&thread)).await.unwrap().is_none());
            assert_eq!(driver.starts.load(SeqCst),1);
            assert_eq!(driver.steers.load(SeqCst),0);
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
            assert!(matches!(parked.check(&state,db).await.unwrap(),super::super::parents::Step::Start(_)));
            assert!(Box::pin(requester::resume(&state,db,&draft,&driver,None)).await.unwrap());
            assert_eq!(driver.starts.load(SeqCst),2);
            assert!(driver.reports.lock().unwrap().last().unwrap().contains(if answered{"The second draft."}else{"canceled"}));
            let next=driver.reports.lock().unwrap().last().unwrap().clone();
            assert!(next.contains("The pickup is at 11:00") && next.contains(&item));
            assert!(!next.contains("09:00"));
            if answered {
                // Model the next question using only the new turn's input.
                let context:Value=serde_json::from_str(next.lines().next().unwrap()).unwrap();
                let time=context["comments"][0]["text"].as_str().unwrap().split_whitespace().last().unwrap();
                let resumed=engine::get(db,&held.user_id,&thread.id).await.unwrap();
                response(db,&resumed).await;
                let chat=acks::chat_for_conversation(db,&resumed).await.unwrap().unwrap();
                let (list,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_list_workspaces",&json!({}))).await;
                assert!(!error);
                let follow=json!({"workspace":list["workspaces"][0]["workspace"],"agent_id":target,"text":format!("Can you meet at {time}?"),"wait":true});
                let (reply,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_ask_agent",&follow)).await;
                assert!(!error && reply["asked"]==true,"{}",reply["error"]);
                let sent=stub.messages.lock().unwrap();
                assert_eq!(sent.len(),2);
                assert_eq!(sent[1].1["text"],"Can you meet at 11:00?");
            }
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

#[tokio::test]
async fn workspace_review_is_private_first_decision_wins_and_one_allow_survives_key_rotation() {
    registration::TEST_READY
        .scope((), Box::pin(reviewer_roundtrip(false, None)))
        .await;
}
#[tokio::test]
async fn workspace_approval_cannot_be_used_after_a_reviewers_membership_changes() {
    registration::TEST_READY
        .scope((), Box::pin(reviewer_roundtrip(true, None)))
        .await;
}

#[tokio::test]
async fn workspace_credit_wait_keeps_an_unused_approval_once_without_extending_it() {
    registration::TEST_READY
        .scope((), Box::pin(reviewer_roundtrip(false, Some(false))))
        .await;
}

#[tokio::test]
async fn workspace_expired_allow_after_credit_wait_asks_again_instead_of_refusing() {
    registration::TEST_READY
        .scope((), Box::pin(reviewer_roundtrip(false, Some(true))))
        .await;
}

#[tokio::test]
async fn workspace_funding_refusal_before_dispatch_keeps_the_review() {
    registration::TEST_READY
        .scope((), Box::pin(review_flow(false, None, true, false)))
        .await;
}
async fn reviewer_roundtrip(revoke: bool, funding_pause: Option<bool>) {
    Box::pin(review_flow(revoke, funding_pause, false, false)).await;
}
#[tokio::test]
async fn workspace_confirmation_during_credit_wait_keeps_the_original_one_use_receipt() {
    registration::TEST_READY
        .scope((), Box::pin(review_flow(false, Some(false), false, true)))
        .await;
}
async fn review_flow(revoke: bool, funding_pause: Option<bool>, before_send: bool, renew: bool) {
    use crate::test_utils::test_auth_user;
    use authorization::reviews;
    use guild::sync::tests::reviewer;
    let (state, org, stub, server) = organization::fixture().await;
    let db = &state.db;
    let admin = test_auth_user(&reviewer(db, &stub, &org, "admin").await);
    let editor = test_auth_user(&reviewer(db, &stub, &org, "member").await);
    let outside = test_auth_user(&reviewer(db, &stub, &org, "viewer").await);
    let (held, session) = ready(&state).await;
    let driver = Driver::default();
    let (row, thread) = start(&state, &driver, &held, &session).await;
    response(db, &thread).await;
    let card = Box::pin(ask(&state, &thread)).await;
    let id = &card.id;
    assert!(
        Box::pin(reviews::details(&state, &outside, id))
            .await
            .is_err()
    );
    let view = Box::pin(reviews::details(&state, &admin, id))
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&view.request).unwrap(),
        json!({"name":TOOL,"arguments":{"service_id":"fixture","enabled":false}})
    );
    let detail = serde_json::to_value(&view).unwrap();
    assert_eq!(detail["confirmation"]["risk"], "change");
    assert_eq!(
        detail["confirmation"]["reason"],
        card.confirmation.as_ref().unwrap().reason
    );
    assert!(detail["confirmation"].get("workspace_label").is_none());
    let page = Box::pin(reviews::list(&state, &editor, None))
        .await
        .unwrap();
    let page = serde_json::to_value(page).unwrap();
    assert_eq!(page["items"][0]["id"], *id);
    assert!(!page.to_string().contains("fixture"));
    let second = Box::pin(reviews::details(&state, &editor, id))
        .await
        .unwrap();
    let stale = reviews::Answer {
        version: view.version.clone(),
        allow: true,
    };
    assert!(
        Box::pin(reviews::decide(&state, &editor, id, stale))
            .await
            .is_err()
    );
    let result = engine::TurnResult {
        text: "Review".into(),
        session_id: Some("fixture".into()),
        response_id: Some("fixture".into()),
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
    let row = store::owned(db, &row).await.unwrap();
    Box::pin(remote::settle(&state, db, &row, Some(authorization::WAIT)))
        .await
        .unwrap();
    assert_eq!(
        stub.finishes.lock().unwrap()[0].1["until"]["reason"],
        "Waiting for approval"
    );
    for (viewer, reason) in [(&editor, "review"), (&outside, "approval")] {
        use guild::capacity::{Surface, annotate};
        let mut page = json!({"items":[{"id":&row.item,"status":"waiting","assignee":party(),
            "waiting_for":{"type":"authorization","reason":"Waiting for approval"}}]});
        Box::pin(annotate(
            &state,
            &row.workspace_id,
            Some(&viewer.user_id.to_string()),
            Surface::Items,
            &mut page,
        ))
        .await
        .unwrap();
        assert_eq!(
            page["items"][0]["local_wait"],
            json!({"work":"start","reason":reason})
        );
        assert!(!page.to_string().contains(&thread.id));
        if reason == "review" {
            assert_eq!(
                page["items"][0]["approval_review"],
                json!({"card":id,"agent_id":row.agent_id,"organization_id":org})
            );
        } else {
            assert!(!page.to_string().contains(id));
            assert!(page["items"][0].get("approval_review").is_none());
        }
    }
    let (one, two) = tokio::join!(
        Box::pin(reviews::decide(
            &state,
            &admin,
            id,
            reviews::Answer {
                version: view.version,
                allow: true
            }
        )),
        Box::pin(reviews::decide(
            &state,
            &editor,
            id,
            reviews::Answer {
                version: second.version,
                allow: true
            }
        ))
    );
    assert_ne!(one.is_ok(), two.is_ok(), "{one:?} {two:?}");
    let decided = db
        .collection::<Document>(crate::models::guild_review::COLLECTION_NAME)
        .find_one(doc! {"_id":id})
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(decided.get("sealed"), Some(bson::Bson::Null)));
    assert!(
        Box::pin(reviews::details(&state, &editor, id))
            .await
            .is_err()
    );
    Box::pin(authorization::resume(&state, db, &acquire(&state).await))
        .await
        .unwrap();
    scenarios::reoffer(&state, &stub, 2, 2).await;
    let next = store::reserve(db, &acquire(&state).await)
        .await
        .unwrap()
        .unwrap();
    let directory = Directory::connect(&state).await.ok().unwrap();
    let next = remote::claim(&state, db, &next, &directory)
        .await
        .unwrap()
        .unwrap();
    let next = recovery::prepare(db, &next).await.unwrap();
    let lease = remote::Session::resume(&state, db, &next)
        .await
        .unwrap()
        .unwrap();
    let (admitted, continued) = start(&state, &driver, &next, &lease).await;
    assert_ne!(
        thread.credential_api_key_id,
        continued.credential_api_key_id
    );
    let continued = if let Some(expire) = funding_pause {
        use crate::{models::credits::Credits, services::billing};
        response(db, &continued).await;
        let cards = db.collection::<AssistantAcknowledgement>(ACKS);
        let expiry = cards
            .find_one(doc! {"_id":id})
            .await
            .unwrap()
            .unwrap()
            .expires_at;
        let ctx = organization::priced(db, &continued, 0).await;
        assert!(matches!(
            Box::pin(billing::workspace_reserve(db, &ctx)).await,
            Err(AppError::InsufficientCredits)
        ));
        let held = store::owned(db, &admitted).await.unwrap();
        assert_eq!(held.approved_call, Some(pending()));
        Box::pin(remote::settle(&state, db, &held, Some(authorization::WAIT)))
            .await
            .unwrap();
        if renew {
            db.collection::<Document>("assistant_agents").update_one(
                doc!{"_id":&row.agent_id},
                doc!{"$set":{"model":"nyxagent/research"},"$addToSet":{"grants.service_ids":"fixture"}},
            ).await.unwrap();
            Box::pin(execution::publish(
                &state,
                &admin.user_id.to_string(),
                &row.agent_id,
            ))
            .await
            .unwrap();
        }
        if expire {
            cards
                .update_one(
                    doc! {"_id":id},
                    doc! {"$set":{"expires_at":DateTime::from_millis(0)}},
                )
                .await
                .unwrap();
        }
        db.collection::<Document>("billing_wallet")
            .update_one(
                doc! {"owner_id":&org},
                doc! {"$set":{"balance_credits":Credits::from_whole(10_000_000)}},
            )
            .await
            .unwrap();
        assert!(guild::credit::signal(db, Some(&org)).await.unwrap());
        Box::pin(authorization::resume(&state, db, &acquire(&state).await))
            .await
            .unwrap();
        scenarios::reoffer(&state, &stub, 3, 3).await;
        let fresh = store::reserve(db, &acquire(&state).await)
            .await
            .unwrap()
            .unwrap();
        let fresh = remote::claim(&state, db, &fresh, &directory)
            .await
            .unwrap()
            .unwrap();
        let fresh = recovery::prepare(db, &fresh).await.unwrap();
        let lease = remote::Session::resume(&state, db, &fresh)
            .await
            .unwrap()
            .unwrap();
        let (resumed, thread) = Box::pin(start(&state, &driver, &fresh, &lease)).await;
        assert!(resumed.credit_resume && resumed.refused_calls.is_empty());
        assert_ne!(
            continued.credential_api_key_id,
            thread.credential_api_key_id
        );
        if expire {
            assert!(resumed.approved_call.is_none());
            assert_eq!(resumed.reconfirm_calls, vec![pending()]);
            let chat = acks::chat_for_conversation(db, &thread)
                .await
                .unwrap()
                .unwrap();
            assert!(
                authorization::dispatch(db, &chat, pending(), Some(id))
                    .await
                    .is_err()
            );
            response(db, &thread).await;
            let replacement = Box::pin(ask(&state, &thread)).await;
            assert_ne!(replacement.id, *id);
            server.abort();
            db.drop().await.unwrap();
            return;
        }
        let rebound = cards.find_one(doc! {"_id":id}).await.unwrap().unwrap();
        assert_eq!(rebound.expires_at, expiry);
        assert_eq!(rebound.api_key_id, thread.credential_api_key_id);
        assert_eq!(resumed.approval_receipt, Some(row.id.clone()));
        thread
    } else {
        continued
    };
    let chat = acks::chat_for_conversation(db, &continued)
        .await
        .unwrap()
        .unwrap();
    let call = authorization::dispatch(db, &chat, pending(), Some(id))
        .await
        .unwrap();
    let request = json!({"name":TOOL,"arguments":{"service_id":"fixture","enabled":false}});
    let bound = reviews::bind(&state, &chat, call, request, Some(id))
        .await
        .unwrap();
    if revoke {
        db.collection::<Document>("org_memberships")
            .update_many(
                doc! {"org_user_id":&org},
                doc! {"$inc":{"eligibility_revision":1_i64}},
            )
            .await
            .unwrap();
    }
    let args = json!({"acknowledgement_id":id,"service_id":"fixture","enabled":false});
    let attempt = authorization::CALL
        .scope(
            bound,
            Box::pin(async {
                let need = acks::confirmation_needed(db, &chat, ActionFacts::of(Change), false)
                    .await?
                    .ask()
                    .unwrap();
                let (decision, action) = acks::FundedAction::prepare(
                    &chat,
                    Box::pin(acks::confirm_action(
                        db,
                        &chat,
                        TOOL,
                        &args,
                        &need,
                        "Disable service",
                    )),
                )
                .await?;
                let action = action.unwrap();
                if before_send {
                    let ctx = organization::priced(db, &continued, 0).await;
                    assert!(matches!(
                        Box::pin(crate::services::mcp_service::fund_action(
                            db,
                            &state.billing,
                            &ctx,
                            Some(&chat),
                            Some(action)
                        ))
                        .await,
                        Err(AppError::InsufficientCredits)
                    ));
                } else {
                    Box::pin(action.consume(db, &chat)).await?;
                }
                Ok::<_, AppError>(decision)
            }),
        )
        .await;
    if before_send {
        assert!(attempt.unwrap().is_none());
        let fresh = jobs(db)
            .find_one(doc! {"_id":continued.guild_run_id.as_ref()})
            .await
            .unwrap()
            .unwrap();
        assert!(fresh.credit_wait);
        assert_eq!(fresh.approved_call, Some(pending()));
        assert_eq!(
            db.collection::<Document>(ACKS)
                .count_documents(doc! {"_id":id,"status":"allowed"})
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            db.collection::<Document>(crate::models::guild_review::COLLECTION_NAME)
                .count_documents(doc! {"_id":id,"phase":"decided"})
                .await
                .unwrap(),
            1
        );
        server.abort();
        db.drop().await.unwrap();
        return;
    }
    if revoke {
        assert!(attempt.is_err())
    } else {
        assert!(attempt.unwrap().is_none())
    }
    assert_eq!(
        db.collection::<Document>(ACKS)
            .count_documents(doc! {"_id":id,"status":"used"})
            .await
            .unwrap(),
        u64::from(!revoke)
    );
    server.abort();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_replays_question_before_rechecking_the_target() {
    use crate::handlers::assistant_team::execute_tool;
    registration::TEST_READY.scope((),Box::pin(async{
        let (state,_,stub,server)=guild::sync::tests::fixture().await;
        let db=&state.db;
        let (held,session)=ready(&state).await;
        let driver=Driver::default();
        let (_,thread)=start(&state,&driver,&held,&session).await;
        response(db,&thread).await;
        let chat=acks::chat_for_conversation(db,&thread).await.unwrap().unwrap();
        let (list,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_list_workspaces",&json!({}))).await;
        assert!(!error);
        let args=json!({"workspace":list["workspaces"][0]["workspace"],"agent_id":format!("agt_{:026}",2),"text":"Which draft?","wait":true});
        stub.uncertain.store(true,SeqCst);
        let (reply,error)=Box::pin(execute_tool(&state,&chat,"nyxid__guild_ask_agent",&args)).await;
        assert!(!error && reply["status"]=="pending","{}",reply["error"]);
        stub.stopped_target.store(true,SeqCst);
        let links=db.collection::<Document>(crate::models::guild_link::COLLECTION_NAME);
        links.update_one(doc!{"phase":"sending"},doc!{"$currentDate":{"due_at":true}}).await.unwrap();
        let job=requester::acquire(db,&held.runtime_id).await.unwrap().unwrap();
        Box::pin(requester::drive(&state,db,job,&driver)).await;
        assert!(links.find_one(doc!{"phase":"linked","ask_id":id("ask")}).await.unwrap().is_some());
        {
            let calls=stub.messages.lock().unwrap();
            assert_eq!(calls.len(),2);
            assert_eq!(calls[0],calls[1]);
        }
        server.abort();
        db.drop().await.unwrap();
    })).await
}
