use super::*;
use crate::{
    handlers::assistant_team::execute_tool,
    models::assistant_settings::AccessMode,
    services::{assistant_acknowledgement_service as acks, assistant_settings_service as settings},
};

async fn chat(state: &AppState, agent: &str, mode: AccessMode) -> acks::ChatAuthority {
    member_chat(state, OWNER, agent, mode).await
}

async fn member_chat(
    state: &AppState,
    owner: &str,
    agent: &str,
    mode: AccessMode,
) -> acks::ChatAuthority {
    settings::update(
        &state.db,
        owner,
        settings::Update {
            access_mode: Some(mode),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let row = Box::pin(engine::begin_turn(
        &state.db,
        owner,
        &engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: vec![],
            conversation_id: None,
            agent_id: Some(agent.into()),
            text: "Remind me in ten minutes".into(),
            model: None,
            access_mode: None,
        },
        &state.encryption_keys,
    ))
    .await
    .unwrap();
    acks::for_key(&state.db, owner, Some(&row.credential_api_key_id))
        .await
        .unwrap()
        .unwrap()
}

async fn next_message(
    state: &AppState,
    chat: &acks::ChatAuthority,
    text: &str,
    ack: Option<&str>,
) -> acks::ChatAuthority {
    let row = engine::get(&state.db, OWNER, &chat.conversation_id)
        .await
        .unwrap();
    Box::pin(engine::finish_turn(
        &state.db,
        &row,
        &row.credential_api_key_id,
        &Uuid::new_v4().to_string(),
        &engine::TurnResult {
            text: "Acknowledged.".into(),
            session_id: None,
            response_id: None,
            error: None,
        },
    ))
    .await
    .unwrap();
    let request: engine::TurnRequest = serde_json::from_value(
        json!({"conversation_id":row.id,"text":text,"acknowledgement_id":ack}),
    )
    .unwrap();
    let next = Box::pin(engine::begin_turn(
        &state.db,
        OWNER,
        &request,
        &state.encryption_keys,
    ))
    .await
    .unwrap();
    acks::for_key(&state.db, OWNER, Some(&next.credential_api_key_id))
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn specialist_reminder_is_scoped_idempotent_and_cancellable_in_auto() {
    let (state, _, server) = setup("specialist_reminder").await;
    let agent = specialist(&state).await;
    let chat = chat(&state, &agent.id, AccessMode::Nyxmode).await;
    let args = json!({"text":"Frozen text", "in_minutes":10});
    let tool = "nyxid__reminder";
    let (result, error) = execute_tool(&state, &chat, tool, &args).await;
    assert!(!error, "{}", result["error"]);
    assert_eq!(result["timezone"], "UTC");
    let id = result["id"].as_str().unwrap();
    assert_eq!(execute_tool(&state, &chat, tool, &args).await.0["id"], id);
    let saved = trigger_service::list_for_owner(&state.db, OWNER)
        .await
        .unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].schedule.as_ref().unwrap().max_runs, Some(1));
    assert!(!format!("{:?}", saved[0]).contains("Frozen text"));
    let second = next_message(&state, &chat, "One more reminder in ten minutes", None).await;
    let last = schedule_here(&state, &second).await;
    let cancel = next_message(&state, &second, "Cancel that reminder", None).await;
    let cancel_args = json!({"cancel_id":"latest"});
    let (result, error) = execute_tool(&state, &cancel, tool, &cancel_args).await;
    assert!(!error, "{}", result["error"]);
    assert_eq!(result["cancelled"], last.id);
    assert!(execute_tool(&state, &cancel, tool, &cancel_args).await.1);
    let remaining = trigger_service::list_for_owner(&state.db, OWNER)
        .await
        .unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, id);
    server.abort();
}

#[tokio::test]
async fn one_input_keeps_five_distinct_reminders_including_deleted_ids() {
    let (state, _, server) = setup("multiple_reminders").await;
    let agent = specialist(&state).await;
    let chat = chat(&state, &agent.id, AccessMode::Nyxmode).await;
    let first = json!({"text":"Meeting", "in_minutes":10});
    let (receipt, error) = execute_tool(&state, &chat, TOOL, &first).await;
    assert!(!error, "{}", receipt["error"]);
    let mut ids = vec![receipt["id"].as_str().unwrap().to_owned()];
    for (text, minutes) in [("Meeting", 60), ("Call", 10), ("File", 15), ("Send", 20)] {
        let (answer, error) = execute_tool(
            &state,
            &chat,
            TOOL,
            &json!({"text":text,"in_minutes":minutes}),
        )
        .await;
        assert!(!error, "{}", answer["error"]);
        ids.push(answer["id"].as_str().unwrap().to_owned());
    }
    let input = state
        .db
        .collection::<Document>(crate::models::assistant_message::COLLECTION_NAME)
        .find_one(
            doc! {"conversation_id":&chat.conversation_id,"turn_id":&chat.turn_id,"role":"user"},
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        input
            .get_array("reminder_ids")
            .unwrap()
            .iter()
            .filter_map(|id| id.as_str())
            .collect::<Vec<_>>(),
        ids
    );
    assert_eq!(
        trigger_service::list_for_owner(&state.db, OWNER)
            .await
            .unwrap()
            .len(),
        5
    );
    let equivalent = json!({"text":"Meeting","at":receipt["at"]});
    assert_eq!(
        execute_tool(&state, &chat, TOOL, &equivalent).await,
        (receipt.clone(), false)
    );
    let sixth = json!({"text":"Another","in_minutes":25});
    let (refusal, error) = execute_tool(&state, &chat, TOOL, &sixth).await;
    assert!(error && refusal.to_string().contains("five"));
    trigger_service::delete(&state.db, &saved(&state, &ids[0]).await)
        .await
        .unwrap();
    assert!(execute_tool(&state, &chat, TOOL, &first).await.1);
    assert!(execute_tool(&state, &chat, TOOL, &sixth).await.1);
    assert_eq!(
        trigger_service::list_for_owner(&state.db, OWNER)
            .await
            .unwrap()
            .len(),
        4
    );
    server.abort();
}

#[tokio::test]
async fn multiple_exact_moves_and_cancellations_leave_latest_bound_to_its_first_target() {
    let (state, _, server) = setup("multiple_edits").await;
    let agent = specialist(&state).await;
    let create = chat(&state, &agent.id, AccessMode::Nyxmode).await;
    let mut ids = Vec::new();
    for minutes in [10, 60] {
        let (result, error) = execute_tool(
            &state,
            &create,
            TOOL,
            &json!({"text":"Meeting","in_minutes":minutes}),
        )
        .await;
        assert!(!error, "{}", result["error"]);
        ids.push(result["id"].as_str().unwrap().to_owned());
    }
    let edit = next_message(&state, &create, "Move both reminders", None).await;
    for id in &ids {
        let (result, error) = execute_tool(
            &state,
            &edit,
            TOOL,
            &json!({"reschedule_id":id,"in_minutes":90}),
        )
        .await;
        assert!(!error, "{}", result["error"]);
        assert_eq!(result["id"], *id);
    }
    let cancel = next_message(&state, &edit, "Cancel both reminders", None).await;
    let latest = json!({"reschedule_id":"latest","in_minutes":100});
    let (moved, error) = execute_tool(&state, &cancel, TOOL, &latest).await;
    assert!(!error, "{}", moved["error"]);
    let first = moved["id"].as_str().unwrap();
    let other = ids.iter().find(|id| id.as_str() != first).unwrap();
    let erase = json!({"cancel_id":first});
    assert!(!execute_tool(&state, &cancel, TOOL, &erase).await.1);
    assert!(execute_tool(&state, &cancel, TOOL, &erase).await.1);
    assert!(execute_tool(&state, &cancel, TOOL, &latest).await.1);
    assert!(
        !execute_tool(&state, &cancel, TOOL, &json!({"cancel_id":other}))
            .await
            .1
    );
    assert!(
        trigger_service::list_for_owner(&state.db, OWNER)
            .await
            .unwrap()
            .is_empty()
    );
    server.abort();
}

#[tokio::test]
async fn nyxbot_plain_reminder_needs_no_timezone_setup_or_card() {
    let (state, _, server) = setup("nyxbot_plain_reminder").await;
    let agent = team::ensure_nyxbot(&state.db, OWNER).await.unwrap();
    let chat = chat(&state, &agent.id, AccessMode::Nyxmode).await;
    let args = json!({"label":"Reminder","instruction":"Frozen text","reminder":true,
        "schedule":{"kind":"at","at":(Utc::now()+Duration::minutes(10)).to_rfc3339()}});
    let mut invalid = args.clone();
    invalid["agent"] = json!("someone-else");
    assert!(
        execute_tool(&state, &chat, "nyxid__create_schedule", &invalid)
            .await
            .1
    );
    let mut multiple = args.clone();
    multiple["schedule"]["max_runs"] = json!(2);
    assert!(
        execute_tool(&state, &chat, "nyxid__create_schedule", &multiple)
            .await
            .1
    );
    let (result, error) = execute_tool(&state, &chat, "nyxid__create_schedule", &args).await;
    assert!(!error, "{}", result["error"]);
    assert_eq!(result["timezone"], "UTC");
    assert!(result["id"].is_string());
    assert!(
        settings::get(&state.db, OWNER)
            .await
            .unwrap()
            .timezone
            .is_none()
    );
    let trigger = saved(&state, result["id"].as_str().unwrap()).await;
    let listed = crate::handlers::assistant_schedules::dispatch(
        &state,
        OWNER,
        "list_schedules",
        &json!({"agent_id":agent.id}),
    )
    .await
    .unwrap();
    assert_eq!(listed["schedules"][0]["delivery"]["agent_id"], agent.id);
    assert_eq!(
        listed["schedules"][0]["delivery"]["instruction"],
        "Frozen text"
    );
    assert!(
        matches!(trigger.delivery,TriggerDelivery::Assistant{ref agent_id,ref instruction,..} if agent_id.is_empty() && instruction.is_empty())
    );
    make_reminder_due(&state, &trigger).await;
    tick(&state).await.unwrap();
    let run = completed(&state, &trigger).await;
    assert_eq!(run.thread_id.as_ref(), Some(&chat.conversation_id));
    assert_eq!(run.outcome, RunOutcome::Completed);
    server.abort();
}

const TOOL: &str = "nyxid__reminder";

async fn zone_chat(state: &AppState, nyxbot: bool, channel: bool) -> acks::ChatAuthority {
    let agent = if nyxbot {
        team::ensure_nyxbot(&state.db, OWNER).await.unwrap()
    } else {
        specialist(state).await
    };
    let chat = chat(state, &agent.id, AccessMode::Nyxmode).await;
    if channel {
        let (bot, channel, _) =
            result_chat(state, &agent.id, &chat.conversation_id, "telegram").await;
        state.db.collection::<Document>(CONVERSATIONS).update_one(doc!{"_id":&chat.conversation_id},doc!{"$set":{
            "active_turn.origin":"channel",
            "active_turn.asked_from":{"nyxbot_channel_id":&channel,"partition":"private:42","platform":"telegram"},
            "active_turn.channel_context":{"source_event_id":"event","channel_id":&channel,"channel_bot_id":&bot,
                "conversation_kind":"private","sender_kind":"human","guest":false,"original_message":true}
        }}).await.unwrap();
    }
    chat
}

#[tokio::test]
async fn private_and_channel_clocks_ask_once_but_elapsed_or_explicit_times_need_no_zone() {
    for (nyxbot, channel) in [(false, false), (false, true), (true, false), (true, true)] {
        let (state, _, server) = setup("reminder_zone").await;
        let chat = zone_chat(&state, nyxbot, channel).await;
        let tool = if nyxbot {
            "nyxid__create_schedule"
        } else {
            TOOL
        };
        let args = |mut time: Value| {
            if nyxbot {
                time["kind"] = json!("at");
                json!({"label":"Reminder","instruction":"Offer","reminder":true,"schedule":time})
            } else {
                time["text"] = json!("Offer");
                time
            }
        };
        let local = (Utc::now() + Duration::days(2))
            .format("%Y-%m-%dT17:00")
            .to_string();
        let clock = args(json!({"at":local}));
        let (reason, error) = execute_tool(&state, &chat, tool, &clock).await;
        assert!(
            error && reason.to_string().contains("Which city are you in?"),
            "{reason}"
        );
        assert!(
            trigger_service::list_for_owner(&state.db, OWNER)
                .await
                .unwrap()
                .is_empty()
        );
        let elapsed = args(json!({"in_minutes":20}));
        assert!(!execute_tool(&state, &chat, tool, &elapsed).await.1);
        let offset = args(json!({"at":format!("{local}:00+05:30")}));
        let (receipt, error) = execute_tool(&state, &chat, tool, &offset).await;
        assert!(!error, "{receipt}");
        assert_eq!(receipt["at"], format!("{local}:00+05:30"));
        assert_eq!(receipt["timezone"], "UTC+05:30");
        let explicit = args(json!({"at":local,"timezone":"Asia/Tokyo"}));
        let (receipt, error) = execute_tool(&state, &chat, tool, &explicit).await;
        assert!(!error, "{receipt}");
        assert_eq!(receipt["at"], format!("{local}:00+09:00"));
        assert_eq!(receipt["timezone"], "Asia/Tokyo");
        let chat = if channel {
            chat
        } else {
            next_message(&state, &chat, "Singapore", None).await
        };
        let mut answer = clock.clone();
        answer["owner_timezone"] = json!("Invalid/City");
        assert!(execute_tool(&state, &chat, tool, &answer).await.1);
        answer["owner_timezone"] = json!("Asia/Singapore");
        let mut guest = chat.clone();
        guest.guest = true;
        assert!(execute_tool(&state, &guest, tool, &answer).await.1);
        assert!(
            settings::get(&state.db, OWNER)
                .await
                .unwrap()
                .timezone
                .is_none()
        );
        let (receipt, error) = execute_tool(&state, &chat, tool, &answer).await;
        assert!(!error, "{receipt}");
        assert_eq!(receipt["at"], format!("{local}:00+08:00"));
        assert_eq!(receipt["timezone"], "Asia/Singapore");
        let trigger = saved(&state, receipt["id"].as_str().unwrap()).await;
        assert_eq!(trigger.reminder.unwrap().channel.is_some(), channel);
        assert_eq!(
            trigger.schedule_state.next_due_at.unwrap().to_rfc3339(),
            format!("{}T09:00:00+00:00", &local[..10])
        );
        answer["owner_timezone"] = json!("Europe/Paris");
        assert!(execute_tool(&state, &chat, tool, &answer).await.1);
        assert_eq!(
            settings::get(&state.db, OWNER)
                .await
                .unwrap()
                .timezone
                .as_deref(),
            Some("Asia/Singapore")
        );
        assert_eq!(execute_tool(&state, &chat, tool, &clock).await.0, receipt);
        server.abort();
    }
}

#[tokio::test]
async fn private_and_channel_reminders_use_the_browser_zone_and_keep_manual_edits() {
    for channel in [false, true] {
        let (state, _, server) = setup("reminder_browser").await;
        settings::initialize_timezone(&state.db, OWNER, chrono_tz::Asia::Singapore, None)
            .await
            .unwrap();
        let chat = zone_chat(&state, false, channel).await;
        let local = (Utc::now() + Duration::days(2))
            .format("%Y-%m-%dT17:00")
            .to_string();
        let args = json!({"text":"Offer","at":local});
        let (result, error) = execute_tool(&state, &chat, TOOL, &args).await;
        assert!(!error, "{result}");
        assert_eq!(result["at"], format!("{local}:00+08:00"));
        settings::update(
            &state.db,
            OWNER,
            settings::Update {
                timezone: Some("Asia/Tokyo".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        settings::initialize_timezone(&state.db, OWNER, chrono_tz::Asia::Singapore, None)
            .await
            .unwrap();
        let (result, error) = execute_tool(&state, &chat, TOOL, &args).await;
        assert!(!error, "{result}");
        assert_eq!(result["at"], format!("{local}:00+09:00"));
        assert_eq!(result["timezone"], "Asia/Tokyo");
        server.abort();
    }
}

#[tokio::test]
async fn a_pending_card_or_a_concurrent_owner_edit_cannot_save_the_proposed_zone() {
    let (state, _, server) = setup("reminder_zone_race").await;
    let agent = specialist(&state).await;
    let chat = chat(&state, &agent.id, AccessMode::AskEveryTime).await;
    let local = (Utc::now() + Duration::days(2))
        .format("%Y-%m-%dT17:00")
        .to_string();
    let mut args = json!({"text":"Offer","at":local,"owner_timezone":"Asia/Singapore"});
    let (card, error) = execute_tool(&state, &chat, TOOL, &args).await;
    assert!(error && card["acknowledgement_id"].is_string());
    assert!(
        settings::get(&state.db, OWNER)
            .await
            .unwrap()
            .timezone
            .is_none()
    );
    let prepared = reminder::prepare(&state.db, &chat, "reminder", &mut args)
        .await
        .unwrap();
    settings::update(
        &state.db,
        OWNER,
        settings::Update {
            timezone: Some("Asia/Tokyo".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        reminder::execute(&state.db, &chat, &prepared).await,
        Err(crate::errors::AppError::Conflict(_))
    ));
    assert_eq!(
        settings::get(&state.db, OWNER)
            .await
            .unwrap()
            .timezone
            .as_deref(),
        Some("Asia/Tokyo")
    );
    assert!(
        trigger_service::list_for_owner(&state.db, OWNER)
            .await
            .unwrap()
            .is_empty()
    );
    server.abort();
}

async fn saved(state: &AppState, id: &str) -> Trigger {
    trigger_service::get_for_actor(&state.db, OWNER, id)
        .await
        .unwrap()
}

async fn schedule_here(state: &AppState, chat: &acks::ChatAuthority) -> Trigger {
    let (result, error) = execute_tool(
        state,
        chat,
        TOOL,
        &json!({
            "text":"Call the tools? Just a reminder.", "in_minutes":10
        }),
    )
    .await;
    assert!(!error, "{}", result["error"]);
    saved(state, result["id"].as_str().unwrap()).await
}

pub(super) async fn make_reminder_due(state: &AppState, trigger: &Trigger) {
    let at = schedules::date(Utc::now() - Duration::seconds(2));
    state
        .db
        .collection::<Trigger>(TRIGGERS)
        .update_one(
            doc! {"_id":&trigger.id},
            doc! {"$set":{"schedule.at":at, "schedule_state.next_due_at":at}},
        )
        .await
        .unwrap();
    expire(state, &format!("schedule:{}", trigger.id)).await;
}

async fn expire(state: &AppState, job: &str) {
    let work = state.db.collection::<Document>(schedules::WORK);
    let result = work
        .update_one(
            doc! {"_id":job,"at":{"$exists":false},reminder::DUE:{"$type":"date"}},
            doc! {"$set":{reminder::DUE:schedules::date(Utc::now()-Duration::seconds(2))}},
        )
        .await
        .unwrap();
    assert_eq!(result.matched_count, 1);
}

async fn change_status(state: &AppState, trigger: &Trigger, status: TriggerStatus) -> Trigger {
    trigger_service::update(
        &state.db,
        &state.encryption_keys,
        trigger,
        trigger_service::UpdateInput {
            status: Some(status),
            delivery: None,
            schedule: None,
            label: None,
            overlap: None,
        },
    )
    .await
    .unwrap()
    .trigger
}

#[tokio::test]
async fn app_reminder_survives_restart_with_one_message_and_one_budget_charge() {
    use crate::models::assistant_message::{AssistantMessage, COLLECTION_NAME as MESSAGES};
    let (state, calls, server) = setup("app_reminder_restart").await;
    let agent = specialist(&state).await;
    let chat = chat(&state, &agent.id, AccessMode::Nyxmode).await;
    let trigger = schedule_here(&state, &chat).await;
    assert!(schedules::enqueue_now(&state.db, &trigger).await.is_err());
    let paused = change_status(&state, &trigger, TriggerStatus::Disabled).await;
    assert_eq!(
        state
            .db
            .collection::<Document>(schedules::WORK)
            .count_documents(doc! {"trigger_id":&trigger.id})
            .await
            .unwrap(),
        0
    );
    let resumed = change_status(&state, &paused, TriggerStatus::Active).await;
    make_reminder_due(&state, &resumed).await;
    let job = schedules::claim(&state.db, &format!("schedule:{}", trigger.id), Utc::now())
        .await
        .unwrap()
        .unwrap();
    let run = schedules::claim_occurrence(&state.db, &job, Utc::now())
        .await
        .unwrap()
        .unwrap();
    let job = schedules::claim(&state.db, &run.id, Utc::now())
        .await
        .unwrap()
        .unwrap();
    let current = saved(&state, &trigger.id).await;
    let started = Box::pin(reminder::admit(&state.db, &job, &run, &current, &agent))
        .await
        .unwrap();
    assert_eq!(started.outcome, RunOutcome::Started);
    // Crash after committing the message, before closing the run.
    expire(&state, &run.id).await;
    let (a, b) = tokio::join!(tick(&state), tick(&state));
    a.unwrap();
    b.unwrap();
    let done = completed(&state, &trigger).await;
    assert_eq!(done.outcome, RunOutcome::Completed);
    assert_eq!(done.thread_id.as_ref(), Some(&chat.conversation_id));
    assert_eq!(done.agent_id.as_ref(), Some(&agent.id));
    assert_eq!(tick(&state).await.unwrap(), 0);
    let messages = state.db.collection::<AssistantMessage>(MESSAGES);
    assert_eq!(
        messages
            .count_documents(doc! {"role":"assistant","conversation_id":&chat.conversation_id})
            .await
            .unwrap(),
        1
    );
    let message = messages
        .find_one(doc! {"_id":&run.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(message.text, "Call the tools? Just a reminder.");
    let budget = state
        .db
        .collection::<Document>(schedules::BUDGETS)
        .find_one(doc! {"_id":OWNER})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(budget.get_i32("daily"), Ok(1));
    assert!(calls.lock().await.is_empty());
    trigger_service::delete(&state.db, &saved(&state, &trigger.id).await)
        .await
        .unwrap();
    server.abort();
}

#[tokio::test]
async fn reminder_rejects_other_targets_guests_and_invalid_times_and_moves_locally() {
    let (state, _, server) = setup("reminder_scope").await;
    let agent = specialist(&state).await;
    let authority = chat(&state, &agent.id, AccessMode::Nyxmode).await;
    let mut guest = authority.clone();
    guest.guest = true;
    let endpoints = crate::services::assistant_account_tools::virtual_service(&authority).endpoints;
    assert!(endpoints.iter().any(|e| e.name == "reminder"));
    assert!(!endpoints.iter().any(|e| e.name == "create_schedule"));
    assert!(
        !crate::services::assistant_account_tools::virtual_service(&guest)
            .endpoints
            .iter()
            .any(|e| e.name == "reminder")
    );
    let args = json!({"text":"Call the tools? Just a reminder.","in_minutes":10});
    assert!(execute_tool(&state, &guest, TOOL, &args).await.1);
    assert!(
        execute_tool(&state, &authority, "nyxid__create_schedule", &args)
            .await
            .1
    );
    for extra in [
        "chat_id",
        "agent",
        "deliver_to",
        "repeat",
        "instruction",
        "_reminder",
    ] {
        let mut invalid = args.clone();
        invalid[extra] = json!("invalid");
        assert!(execute_tool(&state, &authority, TOOL, &invalid).await.1);
    }
    for (minutes, reason) in [(-1, "future"), (530000, "one year")] {
        let (result, error) = execute_tool(
            &state,
            &authority,
            TOOL,
            &json!({"text":"Here","in_minutes":minutes}),
        )
        .await;
        assert!(error);
        assert!(result.to_string().contains(reason), "{}", result["error"]);
    }
    settings::update(
        &state.db,
        OWNER,
        settings::Update {
            timezone: Some("Asia/Singapore".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let trigger = schedule_here(&state, &authority).await;
    let local = (Utc::now() + Duration::days(2))
        .format("%Y-%m-%dT13:20")
        .to_string();
    let (moved, error) = execute_tool(
        &state,
        &authority,
        TOOL,
        &json!({"reschedule_id":"latest","at":local}),
    )
    .await;
    assert!(!error, "{}", moved["error"]);
    assert_eq!(moved["at"], format!("{local}:00+08:00"));
    let other = team::ensure_nyxbot(&state.db, OWNER).await.unwrap();
    let foreign = chat(&state, &other.id, AccessMode::Nyxmode).await;
    assert!(
        execute_tool(&state, &foreign, TOOL, &json!({"cancel_id":trigger.id}))
            .await
            .1
    );
    assert!(
        !execute_tool(&state, &authority, TOOL, &json!({"cancel_id":"latest"}))
            .await
            .1
    );
    assert!(execute_tool(&state, &authority, TOOL, &args).await.1);
    server.abort();
}

#[tokio::test]
async fn ask_binds_the_exact_reminder_and_consumes_one_card() {
    let (state, _, server) = setup("reminder_ask").await;
    let agent = specialist(&state).await;
    let chat = chat(&state, &agent.id, AccessMode::AskEveryTime).await;
    let mut args = json!({"text":"Plain reminder","in_minutes":10});
    let (card, error) = execute_tool(&state, &chat, TOOL, &args).await;
    assert!(error);
    let id = card["acknowledgement_id"]
        .as_str()
        .expect("action confirmation");
    assert!(
        trigger_service::list_for_owner(&state.db, OWNER)
            .await
            .unwrap()
            .is_empty()
    );
    acks::decide(&state.db, OWNER, &chat.conversation_id, id, true)
        .await
        .unwrap();
    let requested = engine::get(&state.db, OWNER, &chat.conversation_id)
        .await
        .unwrap()
        .active_turn
        .unwrap()
        .started_at;
    let chat = next_message(&state, &chat, "Continue after approval", Some(id)).await;
    args["acknowledgement_id"] = json!(id);
    let mut changed = args.clone();
    changed["text"] = json!("Changed");
    assert!(execute_tool(&state, &chat, TOOL, &changed).await.1);
    let (result, error) = execute_tool(&state, &chat, TOOL, &args).await;
    assert!(!error, "{}", result["error"]);
    let approved = saved(&state, result["id"].as_str().unwrap()).await;
    assert_eq!(
        approved.schedule_state.next_due_at,
        Some(requested + Duration::minutes(10))
    );
    assert!(execute_tool(&state, &chat, TOOL, &args).await.1);
    assert_eq!(
        trigger_service::list_for_owner(&state.db, OWNER)
            .await
            .unwrap()
            .len(),
        1
    );
    server.abort();
}

#[tokio::test]
async fn telegram_group_reminder_keeps_the_asking_chat_and_rechecks_posting() {
    use crate::models::nyxbot_channel::THREADS_COLLECTION_NAME as CHATS;
    for (revoked, interrupted) in [(false, false), (true, false), (false, true)] {
        let (mut state, calls, server) = setup("telegram_reminder").await;
        let (client, requests, transport_server) = result_transport().await;
        state.http_client = client;
        let agent = specialist(&state).await;
        let chat = chat(&state, &agent.id, AccessMode::Nyxmode).await;
        let (bot, channel, id) =
            result_chat(&state, &agent.id, &chat.conversation_id, "telegram").await;
        let chats = state.db.collection::<Document>(CHATS);
        chats
            .update_one(
                doc! {"_id":&id},
                doc! {"$set":{"kind":"group","partition":"group:42"}},
            )
            .await
            .unwrap();
        let threads = state.db.collection::<Document>(CONVERSATIONS);
        threads.update_one(doc!{"_id":&chat.conversation_id},doc!{"$set":{
            "active_turn.origin":"channel",
            "active_turn.asked_from":{"nyxbot_channel_id":&channel,"partition":"group:42","platform":"telegram"},
            "active_turn.channel_context":{"source_event_id":"event","channel_id":&channel,"channel_bot_id":&bot,
                "conversation_kind":"group","sender_kind":"human","guest":false,"original_message":true},
            "reply_channel":{"nyxbot_channel_id":&channel,"partition":"private:other","platform":"telegram"}
        }}).await.unwrap();
        let trigger = schedule_here(&state, &chat).await;
        assert_eq!(
            trigger
                .reminder
                .as_ref()
                .unwrap()
                .channel
                .as_ref()
                .unwrap()
                .chat_id,
            id
        );
        if revoked {
            chats
                .update_one(doc! {"_id":&id}, doc! {"$set":{"allow_posts":false}})
                .await
                .unwrap();
        }
        make_reminder_due(&state, &trigger).await;
        if interrupted {
            // Simulate the worker disappearing after the provider accepted
            // the request but before that fact reached our journal.
            crate::services::durable_wake_tests::drop_after(
                "text_part_provider_accepted",
                Box::pin(tick(&state)),
            )
            .await;
            assert_eq!(requests.lock().await.len(), 1);
            let epoch = mongodb::bson::DateTime::from_millis(0);
            let run=state.db.collection::<TriggerRun>(RUNS).find_one_and_update(
                doc!{"trigger_id":&trigger.id,"outcome":"started"},
                doc!{"$set":{"result_delivery.lease_until":epoch,"result_delivery.retry_at":epoch}},
            ).await.unwrap().unwrap();
            expire(&state, &run.id).await;
        }
        let (a, b) = tokio::join!(tick(&state), tick(&state));
        a.unwrap();
        b.unwrap();
        let done = completed(&state, &trigger).await;
        assert_eq!(tick(&state).await.unwrap(), 0);
        let sent = requests.lock().await;
        if revoked {
            assert_eq!(done.outcome, RunOutcome::Failed);
            assert!(sent.is_empty());
        } else {
            assert_eq!(
                done.outcome,
                if interrupted {
                    RunOutcome::Failed
                } else {
                    RunOutcome::Completed
                }
            );
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].1["chat_id"], "42");
            assert_eq!(sent[0].1["text"], "Call the tools? Just a reminder.");
        }
        assert!(calls.lock().await.is_empty());
        server.abort();
        transport_server.abort();
    }
}

#[tokio::test]
async fn organization_reminder_belongs_to_acting_member_and_rechecks_membership() {
    use crate::services::{feature_flag_service as flags, org_agent_tests::Fixture};
    for revoked in [false, true] {
        let f = Fixture::new("member_reminder").await;
        let (agent, _) = f.create().await;
        let state = &f.state;
        flags::set_platform_override(
            &state.db,
            flags::NYXAGENT_ENGINE_FLAG_KEY,
            &flags::FlagTarget::Global,
            true,
            &f.admin,
        )
        .await
        .unwrap();
        schedules::indexes(&state.db).await.unwrap();
        let chat = member_chat(state, &f.member, &agent.id, AccessMode::Nyxmode).await;
        let (result, error) = execute_tool(
            state,
            &chat,
            TOOL,
            &json!({"text":"Member reminder","in_minutes":10}),
        )
        .await;
        assert!(!error, "{}", result["error"]);
        let trigger =
            trigger_service::get_for_actor(&state.db, &f.member, result["id"].as_str().unwrap())
                .await
                .unwrap();
        assert_eq!(trigger.user_id, f.member);
        assert!(
            trigger_service::get_for_actor(&state.db, &f.admin, &trigger.id)
                .await
                .is_err()
        );
        if revoked {
            f.repromote_member().await;
        }
        make_reminder_due(state, &trigger).await;
        tick(state).await.unwrap();
        let run = completed(state, &trigger).await;
        if revoked {
            assert_eq!(run.outcome, RunOutcome::Skipped);
            assert!(run.thread_id.is_none());
        } else {
            assert_eq!(run.outcome, RunOutcome::Completed);
            assert_eq!(run.thread_id, Some(chat.conversation_id));
        }
        f.readiness.abort();
    }
}

#[tokio::test]
async fn lark_group_reminder_uses_the_verified_channel_origin_and_frozen_text() {
    use crate::handlers::channel_relay::TEST_REPLY_ADAPTERS;
    use crate::models::assistant_conversation::{ChannelOrigin, TurnOrigin};
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
    let (state, calls, server) = setup("lark_group_reminder").await;
    let agent = specialist(&state).await;
    let thread = team::home_thread(&state.db, &state.encryption_keys, &agent)
        .await
        .unwrap();
    let (bot, channel, id) = result_chat(&state, &agent.id, &thread.id, "lark").await;
    state
        .db
        .collection::<Document>(crate::models::nyxbot_channel::THREADS_COLLECTION_NAME)
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"kind":"group","partition":"group:42"}},
        )
        .await
        .unwrap();
    let local = MockServer::start().await;
    Mock::given(path("/open-apis/auth/v3/tenant_access_token/internal"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code":0,"tenant_access_token":"tenant","expire":7200})),
        )
        .mount(&local)
        .await;
    Mock::given(path("/open-apis/im/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code":0,"data":{"message_id":"sent"}})),
        )
        .mount(&local)
        .await;
    TEST_REPLY_ADAPTERS.lock().unwrap().insert(
        bot.clone(),
        Arc::new(
            crate::services::channel_adapters::lark::LarkFamilyAdapter::media_test_adapter(
                &local.uri(),
                "lark",
            ),
        ),
    );
    let request: engine::TurnRequest = serde_json::from_value(
        json!({"conversation_id":thread.id,"text":"Remind me here in ten minutes"}),
    )
    .unwrap();
    let mut start = engine::TurnStart::from(&request);
    start.origin = TurnOrigin::Channel;
    start.reply_channel = Some(ChannelOrigin {
        nyxbot_channel_id: channel.clone(),
        partition: "group:42".into(),
        platform: "lark".into(),
        org_execution: None,
        native_event_id: None,
        thread: None,
    });
    start.channel_context = Some(
        serde_json::from_value(json!({
            "source_event_id":"lark-event","channel_id":channel,"channel_bot_id":bot,
            "conversation_kind":"group","sender_kind":"human","guest":false,"original_message":true
        }))
        .unwrap(),
    );
    let row = Box::pin(engine::begin_turn(
        &state.db,
        OWNER,
        start,
        &state.encryption_keys,
    ))
    .await
    .unwrap();
    let authority = acks::for_key(&state.db, OWNER, Some(&row.credential_api_key_id))
        .await
        .unwrap()
        .unwrap();
    let trigger = schedule_here(&state, &authority).await;
    make_reminder_due(&state, &trigger).await;
    tick(&state).await.unwrap();
    let run = completed(&state, &trigger).await;
    TEST_REPLY_ADAPTERS.lock().unwrap().remove(&bot);
    assert_eq!(run.outcome, RunOutcome::Completed);
    let requests = local.received_requests().await.unwrap();
    let posts: Vec<_> = requests
        .iter()
        .filter(|r| r.url.path() == "/open-apis/im/v1/messages")
        .collect();
    assert_eq!(posts.len(), 1);
    let payload: Value = posts[0].body_json().unwrap();
    assert_eq!(payload["receive_id"], "42");
    assert!(
        payload["content"]
            .as_str()
            .unwrap()
            .contains("Call the tools? Just a reminder.")
    );
    assert!(calls.lock().await.is_empty());
    server.abort();
}
