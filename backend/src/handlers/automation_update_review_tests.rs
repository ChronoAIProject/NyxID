use axum::extract::{Path, Query, State};
use futures::TryStreamExt;
use mongodb::bson::{self, doc};
use serde_json::json;
use uuid::Uuid;

use crate::{
    errors::AppError,
    handlers::{
        assistant_nyxagent::{HistoryQuery, history},
        assistant_schedules, assistant_team,
    },
    models::{
        assistant_acknowledgement::{AssistantAcknowledgement, COLLECTION_NAME as ACKS},
        assistant_settings::AccessMode,
        audit_log::COLLECTION_NAME as AUDIT_LOGS,
        trigger::{
            COLLECTION_NAME as TRIGGERS, Trigger, TriggerDelivery, TriggerTokenLocation,
            TriggerVerification,
        },
        trigger_schedule::{ConfirmationPolicy, DeliverTo, OverlapPolicy, TriggerSource},
    },
    services::{
        assistant_acknowledgement_service as acks,
        assistant_authority_tests::{fixture as specialist_fixture, orchestrator_fixture},
        assistant_notification_service::{self as notifications, ListQuery},
        assistant_settings_service as settings,
        assistant_team_service::{self as team, CreateRequest, GrantTargets},
        trigger_service,
    },
    test_utils::test_auth_user,
};

async fn owner_card(
    state: &crate::AppState,
    owner: &str,
    conversation_id: &str,
    card_id: &str,
) -> serde_json::Value {
    let page = history(
        State(state.clone()),
        test_auth_user(owner),
        Path(conversation_id.to_owned()),
        Query(HistoryQuery::default()),
    )
    .await
    .unwrap()
    .0;
    let dto = serde_json::to_value(page).unwrap();
    dto["acknowledgements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == card_id)
        .expect("card in owner history")
        .clone()
}

#[tokio::test]
async fn update_schedule_confirmation_exposes_exact_pending_mutation_to_owner_card() {
    let f = orchestrator_fixture("automation_update_repro").await;
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            access_mode: Some(AccessMode::Nyxmode),
            timezone: Some("Asia/Singapore".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let created = assistant_schedules::dispatch(
        &f.state,
        &f.owner,
        "create_schedule",
        &json!({
            "label": "Daily market digest",
            "instruction": "Summarize yesterday's close in three bullets.",
            "schedule": {
                "kind": "cron",
                "expression": "0 8 * * 1-5",
                "timezone": "Asia/Singapore"
            },
        }),
    )
    .await
    .unwrap();
    let trigger_id = created["schedule"]["id"].as_str().unwrap().to_owned();

    let proposed_instruction =
        "Summarize yesterday's close, list top 5 movers, and flag any earnings surprises.";
    let (refusal, is_error) = assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__update_schedule",
        &json!({
            "id": trigger_id,
            "instruction": proposed_instruction,
        }),
    )
    .await;
    assert!(is_error);
    assert_eq!(refusal["error"], "acknowledgement_required");
    let card_id = refusal["acknowledgement_id"].as_str().unwrap().to_owned();

    let card = owner_card(&f.state, &f.owner, &f.row.id, &card_id).await;

    // Summary must remain bounded and free of instruction text.
    assert!(
        !card["summary"]
            .as_str()
            .unwrap()
            .contains(proposed_instruction),
        "card summary must not include instruction prose"
    );

    // Owner card response must expose the authoritative pending mutation.
    let review = card
        .get("automation_update")
        .and_then(|v| v.as_object())
        .expect("owner card must expose automation_update pending mutation");
    assert_eq!(review["trigger_id"], trigger_id);
    assert_eq!(review["source"], "schedule");
    assert_eq!(review["stale"], false);
    assert!(
        !review.contains_key("base_state_digest"),
        "internal base_state_digest must not leak in response DTO"
    );
    assert!(
        !review.contains_key("proposed_agent_id"),
        "internal proposed_agent_id must not leak in response DTO"
    );
    assert_eq!(review["changed_fields"], json!(["instruction"]));
    assert_eq!(
        review["unchanged_fields"],
        json!([
            "label",
            "paused",
            "schedule",
            "agent",
            "thread_policy",
            "deliver_to",
            "overlap"
        ])
    );
    assert_eq!(
        review["current"]["instruction"],
        "Summarize yesterday's close in three bullets."
    );
    assert_eq!(review["proposed"]["instruction"], proposed_instruction);
    assert_eq!(review["current"]["schedule"]["expression"], "0 8 * * 1-5");
    assert_eq!(review["current"]["schedule"]["timezone"], "Asia/Singapore");
    assert_eq!(review["current"]["agent_name"], "NyxBot");
    assert_eq!(review["current"]["thread_policy"], "home");
    assert_eq!(review["current"]["deliver_to"], json!({ "type": "thread" }));
    assert_eq!(review["current"]["overlap"], "skip");
}

#[tokio::test]
async fn stale_update_schedule_card_refuses_after_automation_changes() {
    let f = orchestrator_fixture("automation_update_stale_repro").await;
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            access_mode: Some(AccessMode::Nyxmode),
            timezone: Some("Asia/Singapore".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let created = assistant_schedules::dispatch(
        &f.state,
        &f.owner,
        "create_schedule",
        &json!({
            "label": "Daily digest",
            "instruction": "Initial instruction",
            "schedule": {
                "kind": "cron",
                "expression": "0 8 * * 1-5",
                "timezone": "Asia/Singapore"
            },
        }),
    )
    .await
    .unwrap();
    let trigger_id = created["schedule"]["id"].as_str().unwrap().to_owned();

    // Raise confirmation card while automation is on the original schedule/destination.
    let (refusal, is_error) = assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__update_schedule",
        &json!({
            "id": trigger_id,
            "instruction": "Proposed instruction",
        }),
    )
    .await;
    assert!(is_error);
    let card_id = refusal["acknowledgement_id"].as_str().unwrap().to_owned();

    // Owner approves the card, then the automation changes before execution retries.
    acks::decide(&f.state.db, &f.owner, &f.row.id, &card_id, true)
        .await
        .unwrap();
    assistant_schedules::dispatch(
        &f.state,
        &f.owner,
        "update_schedule",
        &json!({
            "id": trigger_id,
            "deliver_to": { "type": "notification" },
        }),
    )
    .await
    .unwrap();

    // History reflects staleness on the approved card before retry.
    let before_retry = owner_card(&f.state, &f.owner, &f.row.id, &card_id).await;
    assert_eq!(before_retry["automation_update"]["stale"], true);

    // Retrying with the old approval must refuse rather than overwrite the changed automation.
    let (retry, retry_error) = assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__update_schedule",
        &json!({
            "id": trigger_id,
            "instruction": "Proposed instruction",
            "acknowledgement_id": card_id,
        }),
    )
    .await;
    assert!(
        retry_error,
        "stale card must refuse rather than execute against a modified automation: {retry}"
    );
    assert_eq!(retry["error"], "acknowledgement_stale");

    // Automation remains at its modified state; card is expired.
    let live = f
        .state
        .db
        .collection::<Trigger>(TRIGGERS)
        .find_one(doc! {"_id": &trigger_id})
        .await
        .unwrap()
        .unwrap();
    match live.delivery {
        TriggerDelivery::Assistant {
            instruction,
            deliver_to,
            ..
        } => {
            assert_eq!(instruction, "Initial instruction");
            assert_eq!(deliver_to, DeliverTo::Notification);
        }
        other => panic!("unexpected delivery: {other:?}"),
    }
    let after_retry = owner_card(&f.state, &f.owner, &f.row.id, &card_id).await;
    assert_eq!(after_retry["status"], "expired");
}

#[tokio::test]
async fn update_schedule_review_covers_timing_destination_agent_pause_overlap_and_webhook_policy() {
    let f = orchestrator_fixture("automation_update_all_fields").await;
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            access_mode: Some(AccessMode::Nyxmode),
            timezone: Some("Asia/Singapore".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (specialist, _) = team::create_specialist(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        CreateRequest {
            machines: None,
            logins: None,
            name: "ops".into(),
            description: "Operations specialist".into(),
            display_name: Some("Ops Specialist".into()),
            persona: None,
            voice_instructions: None,
            targets: GrantTargets::default(),
            account_read: false,
            specialty: None,
            created_by: "user",
        },
    )
    .await
    .unwrap()
    .unwrap();

    let created = assistant_schedules::dispatch(
        &f.state,
        &f.owner,
        "create_schedule",
        &json!({
            "label": "Morning check",
            "instruction": "Check service latency.",
            "schedule": {
                "kind": "cron",
                "expression": "0 9 * * *",
                "timezone": "Asia/Singapore"
            },
        }),
    )
    .await
    .unwrap();
    let trigger_id = created["schedule"]["id"].as_str().unwrap().to_owned();

    // Update label, paused, timing (cron + timezone + max_runs), target agent (implicitly switching
    // effective thread_policy from home -> dedicated), destination, and overlap — leaving instruction unchanged.
    let update_args = json!({
        "id": trigger_id,
        "label": "Evening ops check",
        "paused": true,
        "schedule": {
            "kind": "cron",
            "expression": "30 18 * * 1-5",
            "timezone": "America/New_York",
            "max_runs": 12
        },
        "agent": "ops",
        "deliver_to": { "type": "notification" },
        "overlap": "queue"
    });
    let (refusal, is_error) =
        assistant_team::execute_tool(&f.state, &f.chat, "nyxid__update_schedule", &update_args)
            .await;
    assert!(is_error);
    let card_id = refusal["acknowledgement_id"].as_str().unwrap().to_owned();

    let card = owner_card(&f.state, &f.owner, &f.row.id, &card_id).await;
    let review = &card["automation_update"];
    assert_eq!(
        review["changed_fields"],
        json!([
            "label",
            "paused",
            "schedule",
            "agent",
            "thread_policy",
            "deliver_to",
            "overlap"
        ])
    );
    assert_eq!(review["unchanged_fields"], json!(["instruction"]));
    assert_eq!(review["current"]["label"], "Morning check");
    assert_eq!(review["proposed"]["label"], "Evening ops check");
    assert_eq!(review["current"]["status"], "active");
    assert_eq!(review["proposed"]["status"], "disabled");
    assert_eq!(review["current"]["schedule"]["timezone"], "Asia/Singapore");
    assert_eq!(
        review["proposed"]["schedule"]["timezone"],
        "America/New_York"
    );
    assert_eq!(review["proposed"]["schedule"]["max_runs"], 12);
    assert_eq!(review["current"]["agent_name"], "NyxBot");
    assert_eq!(review["proposed"]["agent_id"], specialist.id);
    assert_eq!(review["proposed"]["agent_name"], "Ops Specialist");
    assert_eq!(review["current"]["thread_policy"], "home");
    assert_eq!(review["proposed"]["thread_policy"], "dedicated");
    assert_eq!(review["current"]["deliver_to"], json!({ "type": "thread" }));
    assert_eq!(
        review["proposed"]["deliver_to"],
        json!({ "type": "notification" })
    );
    assert_eq!(review["current"]["overlap"], "skip");
    assert_eq!(review["proposed"]["overlap"], "queue");

    // Approve and execute exact update.
    acks::decide(&f.state.db, &f.owner, &f.row.id, &card_id, true)
        .await
        .unwrap();
    let mut approved_args = update_args.clone();
    approved_args["acknowledgement_id"] = json!(card_id);
    let (applied, applied_err) =
        assistant_team::execute_tool(&f.state, &f.chat, "nyxid__update_schedule", &approved_args)
            .await;
    assert!(!applied_err, "approved update must succeed: {applied}");
    assert_eq!(applied["schedule"]["label"], "Evening ops check");
    assert_eq!(applied["schedule"]["status"], "disabled");

    // Also verify webhook assistant automation confirmation_policy review.
    let nyxbot = team::ensure_nyxbot(&f.state.db, &f.owner).await.unwrap();
    let webhook = trigger_service::create(
        &f.state.db,
        &f.state.encryption_keys,
        trigger_service::CreateInput {
            source: TriggerSource::Webhook,
            setup_watch_id: None,
            schedule: None,
            overlap: OverlapPolicy::Skip,
            user_id: f.owner.clone(),
            label: "GitHub deploy hook".into(),
            user_service_id: None,
            verification: TriggerVerification::Token {
                location: TriggerTokenLocation::Bearer,
            },
            delivery: TriggerDelivery::Assistant {
                agent_id: nyxbot.id,
                thread_policy: None,
                instruction: "Inspect deploy webhook.".into(),
                deliver_to: DeliverTo::Thread,
                confirmation_policy: ConfirmationPolicy::Changes,
            },
        },
    )
    .await
    .unwrap();
    let (wh_refusal, wh_err) = assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__update_schedule",
        &json!({
            "id": webhook.trigger.id,
            "confirmation_policy": "destructive"
        }),
    )
    .await;
    assert!(wh_err);
    let wh_card_id = wh_refusal["acknowledgement_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let wh_card = owner_card(&f.state, &f.owner, &f.row.id, &wh_card_id).await;
    let wh_review = &wh_card["automation_update"];
    assert_eq!(wh_review["source"], "webhook");
    assert_eq!(wh_review["changed_fields"], json!(["confirmation_policy"]));
    assert_eq!(
        wh_review["unchanged_fields"],
        json!([
            "label",
            "paused",
            "agent",
            "thread_policy",
            "instruction",
            "deliver_to",
            "overlap"
        ])
    );
    assert_eq!(wh_review["current"]["confirmation_policy"], "changes");
    assert_eq!(wh_review["proposed"]["confirmation_policy"], "destructive");
}

#[tokio::test]
async fn stale_pending_card_marks_stale_refuses_allow_allows_deny_and_issues_fresh_card() {
    let f = orchestrator_fixture("automation_update_stale_pending").await;
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            access_mode: Some(AccessMode::Nyxmode),
            timezone: Some("Asia/Singapore".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let created = assistant_schedules::dispatch(
        &f.state,
        &f.owner,
        "create_schedule",
        &json!({
            "label": "Digest",
            "instruction": "v1",
            "schedule": {
                "kind": "cron",
                "expression": "0 8 * * *",
                "timezone": "Asia/Singapore"
            },
        }),
    )
    .await
    .unwrap();
    let trigger_id = created["schedule"]["id"].as_str().unwrap().to_owned();

    let args = json!({
        "id": trigger_id,
        "instruction": "v2",
    });
    let (first, first_err) =
        assistant_team::execute_tool(&f.state, &f.chat, "nyxid__update_schedule", &args).await;
    assert!(first_err);
    let stale_card_id = first["acknowledgement_id"].as_str().unwrap().to_owned();

    // Simulate scheduler auto-pause (changes status without touching updated_at).
    f.state
        .db
        .collection::<bson::Document>(TRIGGERS)
        .update_one(
            doc! {"_id": &trigger_id},
            doc! {"$set": {"status": "disabled", "schedule_state.pause_reason": "consecutive_failures"}},
        )
        .await
        .unwrap();

    // History surfaces stale=true on the pending card.
    let stale_card = owner_card(&f.state, &f.owner, &f.row.id, &stale_card_id).await;
    assert_eq!(stale_card["status"], "pending");
    assert_eq!(stale_card["automation_update"]["stale"], true);

    // Trying to Allow a stale pending card must fail with Conflict.
    let allow_err = acks::decide(&f.state.db, &f.owner, &f.row.id, &stale_card_id, true)
        .await
        .expect_err("approving a stale card must fail");
    assert!(matches!(allow_err, AppError::Conflict(_)));

    // Calling update_schedule again with identical args raises a fresh card rather than
    // deduplicating onto the stale pending card.
    let (second, second_err) =
        assistant_team::execute_tool(&f.state, &f.chat, "nyxid__update_schedule", &args).await;
    assert!(second_err);
    let fresh_card_id = second["acknowledgement_id"].as_str().unwrap().to_owned();
    assert_ne!(fresh_card_id, stale_card_id);
    let fresh_card = owner_card(&f.state, &f.owner, &f.row.id, &fresh_card_id).await;
    assert_eq!(fresh_card["automation_update"]["stale"], false);
    assert_eq!(
        fresh_card["automation_update"]["current"]["status"],
        "disabled"
    );

    // Denying the stale card still works so the owner can dismiss it cleanly.
    let denied = acks::decide(&f.state.db, &f.owner, &f.row.id, &stale_card_id, false)
        .await
        .expect("denying a stale card must succeed");
    assert_eq!(denied.status, "denied");
}

#[tokio::test]
async fn deleted_automation_and_destroyed_target_specialist_refuse_stale_cards() {
    let f = orchestrator_fixture("automation_update_deleted_and_destroyed").await;
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            access_mode: Some(AccessMode::Nyxmode),
            timezone: Some("Asia/Singapore".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Case A: automation deleted after card approved.
    let created = assistant_schedules::dispatch(
        &f.state,
        &f.owner,
        "create_schedule",
        &json!({
            "label": "To be deleted",
            "instruction": "Old",
            "schedule": {
                "kind": "cron",
                "expression": "0 8 * * *",
                "timezone": "Asia/Singapore"
            },
        }),
    )
    .await
    .unwrap();
    let deleted_id = created["schedule"]["id"].as_str().unwrap().to_owned();
    let (refusal, _) = assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__update_schedule",
        &json!({ "id": deleted_id, "instruction": "New" }),
    )
    .await;
    let card_a = refusal["acknowledgement_id"].as_str().unwrap().to_owned();
    acks::decide(&f.state.db, &f.owner, &f.row.id, &card_a, true)
        .await
        .unwrap();
    assistant_schedules::dispatch(
        &f.state,
        &f.owner,
        "delete_schedule",
        &json!({ "id": deleted_id }),
    )
    .await
    .unwrap();
    assert_eq!(
        owner_card(&f.state, &f.owner, &f.row.id, &card_a).await["automation_update"]["stale"],
        true
    );
    let (retry, retry_err) = assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__update_schedule",
        &json!({
            "id": deleted_id,
            "instruction": "New",
            "acknowledgement_id": card_a,
        }),
    )
    .await;
    assert!(retry_err);
    assert_eq!(retry["error"], "acknowledgement_stale");
    assert_eq!(
        owner_card(&f.state, &f.owner, &f.row.id, &card_a).await["status"],
        "expired"
    );

    // Case B: newly targeted specialist destroyed while card is pending.
    let (specialist, _) = team::create_specialist(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        CreateRequest {
            machines: None,
            logins: None,
            name: "temp-ops".into(),
            description: "Temporary specialist".into(),
            display_name: None,
            persona: None,
            voice_instructions: None,
            targets: GrantTargets::default(),
            account_read: false,
            specialty: None,
            created_by: "user",
        },
    )
    .await
    .unwrap()
    .unwrap();
    let created_b = assistant_schedules::dispatch(
        &f.state,
        &f.owner,
        "create_schedule",
        &json!({
            "label": "Agent reassignment",
            "instruction": "Run report.",
            "schedule": {
                "kind": "cron",
                "expression": "0 10 * * *",
                "timezone": "Asia/Singapore"
            },
        }),
    )
    .await
    .unwrap();
    let trigger_b = created_b["schedule"]["id"].as_str().unwrap().to_owned();
    let (refusal_b, _) = assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__update_schedule",
        &json!({ "id": trigger_b, "agent": "temp-ops" }),
    )
    .await;
    let card_b = refusal_b["acknowledgement_id"].as_str().unwrap().to_owned();
    team::destroy(&f.state.db, &f.owner, &specialist.id)
        .await
        .unwrap();

    assert_eq!(
        owner_card(&f.state, &f.owner, &f.row.id, &card_b).await["automation_update"]["stale"],
        true
    );
    let err = acks::decide(&f.state.db, &f.owner, &f.row.id, &card_b, true)
        .await
        .expect_err("approving card whose target specialist was destroyed must fail");
    assert!(matches!(err, AppError::Conflict(_)));
}

#[tokio::test]
async fn edited_arguments_and_replay_cannot_inherit_approval() {
    let f = orchestrator_fixture("automation_update_tamper_and_replay").await;
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            access_mode: Some(AccessMode::Nyxmode),
            timezone: Some("Asia/Singapore".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let created = assistant_schedules::dispatch(
        &f.state,
        &f.owner,
        "create_schedule",
        &json!({
            "label": "Daily report",
            "instruction": "Original",
            "schedule": {
                "kind": "cron",
                "expression": "0 8 * * *",
                "timezone": "Asia/Singapore"
            },
        }),
    )
    .await
    .unwrap();
    let trigger_id = created["schedule"]["id"].as_str().unwrap().to_owned();

    let (refusal, is_error) = assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__update_schedule",
        &json!({ "id": trigger_id, "instruction": "Approved instruction" }),
    )
    .await;
    assert!(is_error);
    let card_id = refusal["acknowledgement_id"].as_str().unwrap().to_owned();
    acks::decide(&f.state.db, &f.owner, &f.row.id, &card_id, true)
        .await
        .unwrap();

    // Edited instruction cannot use the approval.
    let (tampered, tampered_err) = assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__update_schedule",
        &json!({
            "id": trigger_id,
            "instruction": "Tampered instruction",
            "acknowledgement_id": card_id,
        }),
    )
    .await;
    assert!(tampered_err);
    assert_eq!(tampered["error"], "acknowledgement_invalid");

    // Adding an unapproved destination change cannot use the approval.
    let (extra_field, extra_err) = assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__update_schedule",
        &json!({
            "id": trigger_id,
            "instruction": "Approved instruction",
            "deliver_to": { "type": "notification" },
            "acknowledgement_id": card_id,
        }),
    )
    .await;
    assert!(extra_err);
    assert_eq!(extra_field["error"], "acknowledgement_invalid");

    // Exact approved arguments succeed once.
    let (ok, ok_err) = assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__update_schedule",
        &json!({
            "id": trigger_id,
            "instruction": "Approved instruction",
            "acknowledgement_id": card_id,
        }),
    )
    .await;
    assert!(!ok_err, "exact approved call must succeed: {ok}");
    assert_eq!(
        owner_card(&f.state, &f.owner, &f.row.id, &card_id).await["status"],
        "used"
    );

    // Replaying the same acknowledgement_id a second time refuses.
    let (replay, replay_err) = assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__update_schedule",
        &json!({
            "id": trigger_id,
            "instruction": "Approved instruction",
            "acknowledgement_id": card_id,
        }),
    )
    .await;
    assert!(replay_err);
    assert_eq!(replay["error"], "acknowledgement_invalid");
}

#[tokio::test]
async fn permissions_access_mode_webhook_floor_specialist_and_guest_rules_unchanged() {
    let f = orchestrator_fixture("automation_update_permissions").await;
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            access_mode: Some(AccessMode::Autopilot),
            timezone: Some("Asia/Singapore".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let created = assistant_schedules::dispatch(
        &f.state,
        &f.owner,
        "create_schedule",
        &json!({
            "label": "Autopilot check",
            "instruction": "Initial",
            "schedule": {
                "kind": "cron",
                "expression": "0 8 * * *",
                "timezone": "Asia/Singapore"
            },
        }),
    )
    .await
    .unwrap();
    let trigger_id = created["schedule"]["id"].as_str().unwrap().to_owned();

    // Full access (Autopilot) applies immediately without raising a pending card.
    let secret_auto = "AUTOPILOT_ONLY_INSTRUCTION_SENTINEL";
    let (applied, applied_err) = assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__update_schedule",
        &json!({ "id": trigger_id, "instruction": secret_auto }),
    )
    .await;
    assert!(!applied_err, "Autopilot must apply directly: {applied}");
    let receipts: Vec<AssistantAcknowledgement> = f
        .state
        .db
        .collection(ACKS)
        .find(doc! {"conversation_id": &f.row.id})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    for receipt in &receipts {
        assert!(!receipt.summary.contains(secret_auto));
    }

    // Webhook floor under Nyxmode still requires owner confirmation with automation_update attached.
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            access_mode: Some(AccessMode::Nyxmode),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut webhook_chat = f.chat.clone();
    webhook_chat.confirmation_policy = Some(ConfirmationPolicy::Changes);
    let (wh_refusal, wh_err) = assistant_team::execute_tool(
        &f.state,
        &webhook_chat,
        "nyxid__update_schedule",
        &json!({ "id": trigger_id, "instruction": "From webhook turn" }),
    )
    .await;
    assert!(wh_err);
    assert_eq!(wh_refusal["error"], "acknowledgement_required");
    let wh_card_id = wh_refusal["acknowledgement_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let wh_card = owner_card(&f.state, &f.owner, &f.row.id, &wh_card_id).await;
    assert_eq!(wh_card["confirmation"]["reason"], "webhook");
    assert_eq!(
        wh_card["automation_update"]["proposed"]["instruction"],
        "From webhook turn"
    );

    // Guest is refused without creating any card.
    let mut guest_chat = f.chat.clone();
    guest_chat.guest = true;
    let (guest_refusal, guest_err) = assistant_team::execute_tool(
        &f.state,
        &guest_chat,
        "nyxid__update_schedule",
        &json!({ "id": trigger_id, "instruction": "Guest attempt" }),
    )
    .await;
    assert!(guest_err);
    assert_ne!(guest_refusal["error"], "acknowledgement_required");

    // Specialist is refused with orchestrator_only.
    let sf = specialist_fixture("automation_update_specialist_refusal").await;
    let (spec_refusal, spec_err) = assistant_team::execute_tool(
        &sf.state,
        &sf.chat,
        "nyxid__update_schedule",
        &json!({ "id": trigger_id, "instruction": "Specialist attempt" }),
    )
    .await;
    assert!(spec_err);
    assert_eq!(spec_refusal["error"], "orchestrator_only");
}

#[tokio::test]
async fn instruction_text_never_leaks_to_non_web_surfaces_audit_logs_or_other_users() {
    let f = orchestrator_fixture("automation_update_surface_isolation").await;
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            access_mode: Some(AccessMode::AskEveryTime),
            timezone: Some("Asia/Singapore".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let old_sentinel = "OLD_INSTRUCTION_SENTINEL_3228_NEVER_LEAK";
    let new_sentinel = "NEW_INSTRUCTION_SENTINEL_3228_NEVER_LEAK";
    let created = assistant_schedules::dispatch(
        &f.state,
        &f.owner,
        "create_schedule",
        &json!({
            "label": "Private digest",
            "instruction": old_sentinel,
            "schedule": {
                "kind": "cron",
                "expression": "0 8 * * *",
                "timezone": "Asia/Singapore"
            },
        }),
    )
    .await
    .unwrap();
    let trigger_id = created["schedule"]["id"].as_str().unwrap().to_owned();

    let (refusal, is_error) = assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__update_schedule",
        &json!({ "id": trigger_id, "instruction": new_sentinel }),
    )
    .await;
    assert!(is_error);
    let card_id = refusal["acknowledgement_id"].as_str().unwrap().to_owned();

    // 1. Tool refusal payload (model-facing & fallback transcript surface) must not contain sentinels.
    let refusal_json = refusal.to_string();
    assert!(!refusal_json.contains(old_sentinel));
    assert!(!refusal_json.contains(new_sentinel));

    // 2. Stored card summary (fed to channel notices, group pending lists, voice readback & classifier)
    // and Debug output must never contain instruction sentinels.
    let stored = f
        .state
        .db
        .collection::<AssistantAcknowledgement>(ACKS)
        .find_one(doc! {"_id": &card_id})
        .await
        .unwrap()
        .unwrap();
    assert!(!stored.summary.contains(old_sentinel));
    assert!(!stored.summary.contains(new_sentinel));
    let card_debug = format!("{stored:?}");
    assert!(!card_debug.contains(old_sentinel));
    assert!(!card_debug.contains(new_sentinel));
    let review_debug = format!("{:?}", stored.automation_update.as_ref().unwrap());
    assert!(!review_debug.contains(old_sentinel));
    assert!(!review_debug.contains(new_sentinel));

    // 3. Notifications feed & push notification preview must never contain instruction sentinels.
    let notif_page = notifications::list(
        &f.state,
        &f.owner,
        &ListQuery {
            include_agent_grants: true,
            include_workspace_asks: true,
            cursor: None,
            limit: 50,
            unread_only: false,
            pending_only: false,
            kinds: None,
            since: None,
        },
    )
    .await
    .unwrap();
    let notif_json = serde_json::to_string(&notif_page).unwrap();
    assert!(!notif_json.contains(old_sentinel));
    assert!(!notif_json.contains(new_sentinel));

    // 4. Approve and execute so decision & trigger_updated audit rows are also written, then scan all audit logs.
    acks::decide(&f.state.db, &f.owner, &f.row.id, &card_id, true)
        .await
        .unwrap();
    let (_, exec_err) = assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__update_schedule",
        &json!({
            "id": trigger_id,
            "instruction": new_sentinel,
            "acknowledgement_id": card_id,
        }),
    )
    .await;
    assert!(!exec_err);
    let audit_rows: Vec<bson::Document> = f
        .state
        .db
        .collection(AUDIT_LOGS)
        .find(doc! {"user_id": &f.owner})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert!(!audit_rows.is_empty());
    for row in &audit_rows {
        let text = format!("{row:?}");
        assert!(
            !text.contains(old_sentinel),
            "audit row leaked old instruction"
        );
        assert!(
            !text.contains(new_sentinel),
            "audit row leaked new instruction"
        );
    }

    // 5. A different user cannot read the owner's conversation history or review card.
    let other_user = Uuid::new_v4().to_string();
    let foreign = history(
        State(f.state.clone()),
        test_auth_user(&other_user),
        Path(f.row.id.clone()),
        Query(HistoryQuery::default()),
    )
    .await;
    assert!(foreign.is_err());
}

#[tokio::test]
async fn automation_update_review_is_additive_and_backward_compatible_with_old_replicas() {
    let f = orchestrator_fixture("automation_update_compat").await;
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            access_mode: Some(AccessMode::Nyxmode),
            timezone: Some("Asia/Singapore".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let created = assistant_schedules::dispatch(
        &f.state,
        &f.owner,
        "create_schedule",
        &json!({
            "label": "Compat digest",
            "instruction": "Old text",
            "schedule": {
                "kind": "cron",
                "expression": "0 8 * * *",
                "timezone": "Asia/Singapore"
            },
        }),
    )
    .await
    .unwrap();
    let trigger_id = created["schedule"]["id"].as_str().unwrap().to_owned();
    let (refusal, _) = assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__update_schedule",
        &json!({ "id": trigger_id, "instruction": "New text" }),
    )
    .await;
    let card_id = refusal["acknowledgement_id"].as_str().unwrap().to_owned();

    // New document deserializes cleanly when an older replica ignores unknown `automation_update`.
    let raw = f
        .state
        .db
        .collection::<bson::Document>(ACKS)
        .find_one(doc! {"_id": &card_id})
        .await
        .unwrap()
        .unwrap();
    assert!(raw.contains_key("automation_update"));

    #[derive(serde::Deserialize)]
    struct LegacyAcknowledgementProjection {
        #[serde(rename = "_id")]
        id: String,
        summary: String,
        status: String,
    }
    let old_view: LegacyAcknowledgementProjection = bson::from_document(raw.clone()).unwrap();
    assert_eq!(old_view.id, card_id);
    assert_eq!(old_view.status, "pending");
    assert!(!old_view.summary.contains("New text"));

    // Legacy document without `automation_update` deserializes cleanly into current model.
    let mut without_field = raw;
    without_field.remove("automation_update");
    let modern_from_legacy: AssistantAcknowledgement = bson::from_document(without_field).unwrap();
    assert!(modern_from_legacy.automation_update.is_none());
}
