use super::*;
use crate::{
    models::assistant_system_skills::{
        AssistantSystemSkills, COLLECTION_NAME, DOCUMENT_ID, SystemSkill,
    },
    services::feature_flag_service::SYSTEM_SKILLS_FLAG_KEY,
};

async fn set_flag(h: &Harness, flag: &str, enabled: bool) {
    set_platform_override(
        &h.state.db,
        flag,
        &FlagTarget::User(OWNER.into()),
        enabled,
        OWNER,
    )
    .await
    .unwrap();
}

async fn publish_fixture(h: &Harness) {
    h.state
        .db
        .collection(COLLECTION_NAME)
        .insert_one(AssistantSystemSkills {
            id: DOCUMENT_ID.into(),
            revision: 1,
            skills: vec![SystemSkill {
                reference: h.pin(),
                description: "Research to issue".into(),
                size_bytes: h.zip.len(),
            }],
            updated_by: OWNER.into(),
            updated_at: Utc::now(),
        })
        .await
        .unwrap();
}

async fn assert_built_in_card_instructions(h: &Harness) {
    let inputs = h.inputs.lock().await;
    let sent = serde_json::to_string(inputs.last().expect("turn reached NyxAgent")).unwrap();
    assert!(sent.contains("Built-in skills (selected by NyxID"));
    assert!(sent.contains("use nyxid__propose_skill with its exact skill field"));
    assert!(sent.contains(SKILL));
}

async fn no_grant_or_attachment(h: &Harness, row: &AssistantConversation) {
    let agent = team::agent(&h.state.db, OWNER, row.agent_id.as_deref().unwrap())
        .await
        .unwrap();
    assert!(agent.skills.is_empty());
    assert_eq!(agent.skills_revision, 0);
    assert!(agent.grants.service_ids.is_empty());
    assert!(agent.grants.platform_service_ids.is_empty());
    assert!(!agent.grants.account_read);
    assert_eq!(count(h, ACKS).await, 0);
}

#[tokio::test]
async fn fresh_nyxbot_can_start_a_built_in_by_button_and_resume_after_opt_in() {
    let h = setup(
        "skill_card_inherited_nyxbot",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    publish_fixture(&h).await;
    let row = live_thread(&h).await;
    let plain_card = proposed(&h, &row.id).await;
    let history = history_json(&h, &row.id).await;
    assert_eq!(history["skill_cards"][0]["id"], plain_card);
    assert_eq!(history["skill_cards"][0]["start_mode"], "add_and_start");

    set_flag(&h, SYSTEM_SKILLS_FLAG_KEY, true).await;
    set_flag(&h, SKILL_RUNS_FLAG_KEY, false).await;
    let (_, refused) = tool(
        &h.state,
        &chat(&h, &row.id).await,
        "propose_skill",
        &json!({"skill": SKILL}),
    )
    .await
    .unwrap();
    assert!(refused);
    set_flag(&h, SKILL_RUNS_FLAG_KEY, true).await;
    let card = proposed(&h, &row.id).await;
    let stored = cards::get(&h.state.db, OWNER, &row.id, &card)
        .await
        .unwrap()
        .unwrap();
    assert!(stored.inherited_pin);
    settle(&h, &row.id).await;
    let history = history_json(&h, &row.id).await;
    assert!(
        history["skill_cards"]
            .as_array()
            .unwrap()
            .iter()
            .any(|shown| shown["id"] == card && shown["start_mode"] == "start")
    );
    let result = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        card_key(&h, &row.id, &card).await,
    )
    .await
    .unwrap();
    assert_eq!(result["outcome"], "queued");
    idle(&h, &row.id).await;
    assert_built_in_card_instructions(&h).await;
    let history = history_json(&h, &row.id).await;
    let run = history["skill_runs"][0]["id"].as_str().unwrap();
    assert!(run_of(&h, &row.id, run).await.inherited_pin);

    set_flag(&h, SYSTEM_SKILLS_FLAG_KEY, false).await;
    live_turn(&h, &row.id, "Continue").await;
    settle(&h, &row.id).await;
    let route = || Path((row.id.clone(), run.to_owned()));
    let Json(response) = resume_run(
        State(h.state.clone()),
        test_auth_user(OWNER),
        route(),
        run_key(&h, &row.id, run).await,
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_value(response).unwrap()["reason"],
        "pin_removed"
    );
    set_flag(&h, SYSTEM_SKILLS_FLAG_KEY, true).await;
    let Json(response) = resume_run(
        State(h.state.clone()),
        test_auth_user(OWNER),
        route(),
        run_key(&h, &row.id, run).await,
    )
    .await
    .unwrap();
    assert_eq!(serde_json::to_value(response).unwrap()["outcome"], "queued");
    idle(&h, &row.id).await;
    assert_eq!(run_of(&h, &row.id, run).await.attempts, 2);
    no_grant_or_attachment(&h, &row).await;
    h.finish().await;
}

#[tokio::test]
async fn fresh_specialist_can_start_by_reply_and_retry_only_the_live_exact_built_in() {
    let h = setup(
        "skill_card_inherited_specialist",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    publish_fixture(&h).await;
    set_flag(&h, SYSTEM_SKILLS_FLAG_KEY, true).await;
    let (agent, row) = team::create_specialist(
        &h.state.db,
        &h.state.encryption_keys,
        OWNER,
        team::CreateRequest {
            machines: None,
            logins: None,
            name: "research".into(),
            description: "Research".into(),
            display_name: None,
            persona: None,
            voice_instructions: None,
            targets: Default::default(),
            account_read: false,
            specialty: None,
            created_by: "user",
        },
    )
    .await
    .unwrap()
    .unwrap();
    live_turn(&h, &row.id, "Research this topic").await;
    let card = proposed(&h, &row.id).await;
    settle(&h, &row.id).await;
    h.state
        .db
        .collection::<AssistantAgent>(AGENTS)
        .update_one(
            doc! {"_id": &agent.id},
            doc! {"$set": {format!("system_skill_overrides.{SKILL}"): false}},
        )
        .await
        .unwrap();
    let history = history_json(&h, &row.id).await;
    assert_eq!(history["skill_cards"][0]["outcome"], "pin_disabled");
    assert_eq!(history["skill_cards"][0]["actions"]["start"], false);
    h.state
        .db
        .collection::<AssistantAgent>(AGENTS)
        .update_one(
            doc! {"_id": &agent.id},
            doc! {"$unset": {format!("system_skill_overrides.{SKILL}"): ""}},
        )
        .await
        .unwrap();
    live_turn(&h, &row.id, "start research-to-github-issue").await;
    let (started, refused) = tool(
        &h.state,
        &chat(&h, &row.id).await,
        "start_skill",
        &json!({"card_id": card}),
    )
    .await
    .unwrap();
    assert!(!refused, "{started}");
    let run = started["run_id"].as_str().unwrap();
    let (failed, refused) = tool(
        &h.state,
        &chat(&h, &row.id).await,
        "skill_step",
        &step_args(run, "step-1", "failed", None),
    )
    .await
    .unwrap();
    assert!(!refused, "{failed}");
    settle(&h, &row.id).await;
    let route = || Path((row.id.clone(), run.to_owned()));
    h.state
        .db
        .collection::<AssistantSystemSkills>(COLLECTION_NAME)
        .update_one(
            doc! {"_id": DOCUMENT_ID},
            doc! {"$set": {"skills.0.reference.version": "2.0"}, "$inc": {"revision": 1}},
        )
        .await
        .unwrap();
    assert_eq!(
        history_json(&h, &row.id).await["skill_runs"][0]["stale"],
        "pin_changed"
    );
    let Json(response) = retry_run(
        State(h.state.clone()),
        test_auth_user(OWNER),
        route(),
        run_key(&h, &row.id, run).await,
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_value(response).unwrap()["reason"],
        "pin_changed"
    );
    h.state
        .db
        .collection::<AssistantSystemSkills>(COLLECTION_NAME)
        .update_one(
            doc! {"_id": DOCUMENT_ID},
            doc! {"$set": {"skills.0.reference.version": "1.0"}, "$inc": {"revision": 1}},
        )
        .await
        .unwrap();
    let Json(response) = retry_run(
        State(h.state.clone()),
        test_auth_user(OWNER),
        route(),
        run_key(&h, &row.id, run).await,
    )
    .await
    .unwrap();
    assert_eq!(serde_json::to_value(response).unwrap()["outcome"], "queued");
    idle(&h, &row.id).await;
    assert_built_in_card_instructions(&h).await;
    assert_eq!(run_of(&h, &row.id, run).await.attempts, 2);
    no_grant_or_attachment(&h, &row).await;
    h.finish().await;
}

#[tokio::test]
async fn an_in_flight_attachment_does_not_copy_a_newly_built_in_pin() {
    let h = setup(
        "skill_card_inherited_after_queue",
        crate::models::assistant_settings::AccessMode::Autopilot,
    )
    .await;
    let row = live_thread(&h).await;
    let card = proposed(&h, &row.id).await;
    let pressed = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        card_key(&h, &row.id, &card).await,
    )
    .await
    .unwrap();
    assert_eq!(pressed["outcome"], "attaching");
    settle(&h, &row.id).await;
    let mut event = engine::TurnStart::from(&engine::TurnRequest {
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: Vec::new(),
        agent_id: None,
        conversation_id: Some(row.id.clone()),
        text: String::new(),
        model: None,
        access_mode: None,
    });
    event.origin = crate::models::assistant_conversation::TurnOrigin::Event;
    engine::begin_turn(&h.state.db, OWNER, event, &h.state.encryption_keys)
        .await
        .unwrap();
    publish_fixture(&h).await;
    set_flag(&h, SYSTEM_SKILLS_FLAG_KEY, true).await;

    let chat = chat(&h, &row.id).await;
    let result = super::super::super::agent_skills::dispatch(
        &h.state, &chat, "set_agent_skills",
        &json!({"agent": chat.agent_id, "selection": {"expected_revision": 0, "skills": [h.pin()]}}),
    ).await;
    assert!(matches!(result, Err(AppError::Conflict(_))), "{result:?}");
    let shown = cards::get(&h.state.db, OWNER, &row.id, &card)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shown.status, CardStatus::Stale);
    assert_eq!(shown.outcome, Some(CardOutcome::PinChanged));
    assert_eq!(count(&h, RUNS).await, 0);
    no_grant_or_attachment(&h, &row).await;
    h.finish().await;
}
