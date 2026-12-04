//! Skill runs (#2331 Part 3): the step tool, the run state machine, server
//! waits, turn ends, Stop, Resume, Retry and the duplicate fence, against the
//! real admission, settlement, decision and binder writers.

use super::tests::*;
use super::*;
use crate::{
    errors::AppError,
    models::{
        approval_request::{ApprovalRequest, COLLECTION_NAME as APPROVALS},
        assistant_conversation::ToolFailure,
        assistant_skill_card::{COLLECTION_NAME as CARDS, CardStatus},
        assistant_skill_run::{
            AssistantSkillRun, COLLECTION_NAME as RUNS, ResumeKind, RunState, StepState, WaitKind,
        },
        service_approval_config::ApprovalMode,
    },
    services::{
        agent_skill_service::{self as skills, Selection},
        assistant_acknowledgement_service as acks,
        assistant_authority_tests::{Fixture, chat_for_row},
        assistant_nyxagent as engine, assistant_team_service as team,
    },
};
use futures::TryStreamExt;
use mongodb::bson;
use serde_json::{Value, json};

/// Propose in the fixture's live turn, press Start, and let the next wake
/// carry it: the run is open, bound to that event turn, step 1 running.
async fn started(f: &Fixture, ornn: &Ornn) -> AssistantSkillRun {
    let card_id = id(
        &propose(f, ornn, json!({"skill": RESEARCH, "reason": "Fits"}))
            .await
            .unwrap(),
        0,
    );
    assert_eq!(press_start(f, ornn, &card_id).await, cards::Outcome::Queued);
    event_turn(f).await.unwrap();
    let run = runs_of(f)
        .await
        .into_iter()
        .find(|run| run.card_id == card_id)
        .unwrap();
    assert_eq!(run.steps[0].state, StepState::Running);
    run
}

async fn fetch(f: &Fixture, run: &str) -> AssistantSkillRun {
    runs::get(&f.state.db, &f.owner, &f.row.id, run)
        .await
        .unwrap()
        .unwrap()
}

/// `nyxid__skill_step` from the thread's live turn.
async fn step(
    f: &Fixture,
    run: &str,
    step: &str,
    status: &str,
    detail: Option<&str>,
) -> Result<steps::Applied, Value> {
    let chat = chat(f).await;
    step_as(f, &chat, run, step, status, detail).await
}

async fn step_as(
    f: &Fixture,
    chat: &acks::ChatAuthority,
    run: &str,
    step: &str,
    status: &str,
    detail: Option<&str>,
) -> Result<steps::Applied, Value> {
    let mut args = json!({"run_id": run, "step_id": step, "status": status});
    if let Some(detail) = detail {
        args["detail"] = json!(detail);
    }
    let request = steps::parse_request(&args)?;
    let applied = steps::agent_update(&f.state.db, chat, &request)
        .await
        .unwrap()?;
    // What the tool handler writes after an accepted update.
    steps::emit(
        &f.state.db,
        &f.owner,
        Some(&chat.api_key_id),
        &applied.audits,
    )
    .await;
    Ok(applied)
}

fn error(refused: Result<steps::Applied, Value>) -> String {
    refused.err().expect("refused")["error"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn states(run: &AssistantSkillRun) -> Vec<StepState> {
    run.steps.iter().map(|step| step.state).collect()
}

// ── Done when: the checklist shows at once and its detail updates live ───

#[tokio::test]
async fn a_started_run_shows_at_once_and_coalesces_detail_updates() {
    let (f, ornn) = ready("skill_run_coalesce", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    assert_eq!(run.revision, 1);
    assert_eq!(run.state, RunState::Running);
    // Leading edge: the first detail is visible at once.
    let first = step(&f, &run.id, "step-1", "running", Some("reading 1 of 5"))
        .await
        .unwrap();
    assert_eq!(first.run.revision, 2);
    assert!(first.flush_at.is_none());
    assert_eq!(first.run.steps[0].detail.as_deref(), Some("reading 1 of 5"));
    // Inside the window: held (no revision change, not visible), merged.
    let held = step(&f, &run.id, "step-1", "running", Some("reading 2 of 5"))
        .await
        .unwrap();
    assert_eq!(held.run.revision, 2);
    assert!(
        held.flush_at.is_some(),
        "the first held detail schedules a flush"
    );
    let merged = step(&f, &run.id, "step-1", "running", Some("reading 3 of 5"))
        .await
        .unwrap();
    assert!(merged.flush_at.is_none(), "one flush per window");
    let stored = fetch(&f, &run.id).await;
    assert_eq!(stored.revision, 2);
    assert_eq!(stored.steps[0].detail.as_deref(), Some("reading 1 of 5"));
    assert_eq!(
        stored.pending_detail.as_ref().map(|p| p.text.as_str()),
        Some("reading 3 of 5")
    );
    // The trailing flush makes the latest held detail visible, once.
    assert!(steps::flush(&f.state.db, &f.owner, &run.id).await.unwrap());
    let flushed = fetch(&f, &run.id).await;
    assert_eq!(flushed.revision, 3);
    assert_eq!(flushed.steps[0].detail.as_deref(), Some("reading 3 of 5"));
    assert!(flushed.pending_detail.is_none());
    assert!(!steps::flush(&f.state.db, &f.owner, &run.id).await.unwrap());
    // A status change is always immediate and folds a held detail.
    step(&f, &run.id, "step-1", "running", Some("reading 4 of 5"))
        .await
        .unwrap();
    assert!(fetch(&f, &run.id).await.pending_detail.is_some());
    let done = step(&f, &run.id, "step-1", "done", None).await.unwrap();
    assert_eq!(done.run.revision, 4);
    assert!(done.run.pending_detail.is_none());
    assert_eq!(done.run.steps[0].state, StepState::Done);
    // The sweep is the crash backstop for a held detail whose window ended.
    step(&f, &run.id, "step-2", "running", Some("searching"))
        .await
        .unwrap();
    step(&f, &run.id, "step-2", "running", Some("searching more"))
        .await
        .unwrap();
    assert!(fetch(&f, &run.id).await.pending_detail.is_some());
    tokio::time::sleep(std::time::Duration::from_millis(
        steps::DETAIL_WINDOW_MS as u64 + 200,
    ))
    .await;
    lifecycle::sweep(&f.state.db).await.unwrap();
    let swept = fetch(&f, &run.id).await;
    assert!(swept.pending_detail.is_none());
    assert_eq!(swept.steps[1].detail.as_deref(), Some("searching more"));
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn a_detail_sent_with_done_skipped_or_failed_is_the_steps_final_line() {
    let (f, ornn) = ready("skill_run_final_detail", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    step(&f, &run.id, "step-1", "running", Some("asking the owner"))
        .await
        .unwrap();
    // Done with a detail: that detail is the step's final line.
    let done = step(&f, &run.id, "step-1", "done", Some("question agreed"))
        .await
        .unwrap();
    assert_eq!(done.run.steps[0].state, StepState::Done);
    assert_eq!(done.run.steps[0].detail.as_deref(), Some("question agreed"));
    // Without one, a finished step's live line is cleared.
    step(&f, &run.id, "step-2", "running", Some("searching"))
        .await
        .unwrap();
    let skipped = step(&f, &run.id, "step-2", "skipped", None).await.unwrap();
    assert_eq!(skipped.run.steps[1].state, StepState::Skipped);
    assert_eq!(skipped.run.steps[1].detail, None);
    // A held live detail is folded first, then the final line replaces it.
    step(&f, &run.id, "step-3", "running", Some("drafting"))
        .await
        .unwrap();
    step(&f, &run.id, "step-3", "running", Some("drafting more"))
        .await
        .unwrap();
    assert!(fetch(&f, &run.id).await.pending_detail.is_some());
    let failed = step(
        &f,
        &run.id,
        "step-3",
        "failed",
        Some("repository is archived"),
    )
    .await
    .unwrap();
    assert_eq!(failed.run.steps[2].state, StepState::Failed);
    assert_eq!(
        failed.run.steps[2].detail.as_deref(),
        Some("repository is archived")
    );
    assert!(failed.run.pending_detail.is_none());
    // The final lines are stored, and no later flush overwrites them.
    assert!(!steps::flush(&f.state.db, &f.owner, &run.id).await.unwrap());
    let stored = fetch(&f, &run.id).await;
    assert_eq!(stored.steps[0].detail.as_deref(), Some("question agreed"));
    assert_eq!(stored.steps[1].detail, None);
    assert_eq!(
        stored.steps[2].detail.as_deref(),
        Some("repository is archived")
    );
    assert_eq!(stored.state, RunState::Failed);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn steps_follow_the_ordering_rules_and_refusal_codes() {
    let (f, ornn) = ready("skill_run_rules", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    let refuse = |status: &'static str, step_id: &'static str| {
        let (f, run) = (&f, run.id.clone());
        async move { error(step(f, &run, step_id, status, None).await) }
    };
    assert_eq!(refuse("running", "step-2").await, "step_order");
    assert_eq!(refuse("done", "step-3").await, "step_order");
    assert_eq!(refuse("running", "step-9").await, "step_not_found");
    assert_eq!(
        error(
            step_as(
                &f,
                &chat(&f).await,
                &uuid::Uuid::new_v4().to_string(),
                "step-1",
                "done",
                None
            )
            .await
        ),
        "run_not_found"
    );
    let invalid =
        steps::parse_request(&json!({"run_id": &run.id, "step_id": "step-1", "status": "paused"}));
    assert_eq!(invalid.err().unwrap()["error"], "invalid_status");
    // A question the agent asks: waiting, then running again.
    step(&f, &run.id, "step-1", "waiting", None).await.unwrap();
    assert_eq!(fetch(&f, &run.id).await.state, RunState::Waiting);
    step(&f, &run.id, "step-1", "running", None).await.unwrap();
    step(&f, &run.id, "step-1", "done", None).await.unwrap();
    assert_eq!(refuse("running", "step-1").await, "invalid_status");
    step(&f, &run.id, "step-2", "skipped", None).await.unwrap();
    step(&f, &run.id, "step-3", "running", Some("opening"))
        .await
        .unwrap();
    let ended = step(&f, &run.id, "step-3", "done", None).await.unwrap();
    assert_eq!(ended.run.state, RunState::Done);
    assert!(!ended.run.open);
    assert!(row(&f).await.open_skill_run_id.is_none(), "marker cleared");
    assert_eq!(refuse("done", "step-3").await, "run_finished");
    // Audit: identifiers, states, codes and counts only.
    let records = audits(&f, "assistant_skill_step_changed").await;
    assert!(records.len() >= 6);
    let completed = audits(&f, "assistant_skill_run_completed").await;
    assert_eq!(completed.len(), 1);
    let text = serde_json::to_string(&(&records, &completed)).unwrap();
    for secret in [
        "Agree the question",
        "Research it",
        "opening",
        "GitHub issue",
    ] {
        assert!(!text.contains(secret), "{secret}");
    }
    f.state.db.drop().await.unwrap();
}

// ── Done when: a specialist's run is its own ─────────────────────────────

#[tokio::test]
async fn each_agent_updates_only_its_own_run() {
    let f = crate::services::assistant_authority_tests::direct_fixture("skill_run_owners").await;
    enable(&f).await;
    ensure_indexes(&f.state.db).await.unwrap();
    let ornn = Ornn::standard();
    attach(&f, &ornn, RESEARCH).await;
    let specialist_run = started(&f, &ornn).await;
    // NyxBot's own thread and run, from the same owner.
    let nyxbot_row = engine::get(&f.state.db, &f.owner, &f.nyxbot_thread)
        .await
        .unwrap();
    let nyxbot = Fixture {
        state: f.state.clone(),
        owner: f.owner.clone(),
        row: nyxbot_row.clone(),
        chat: chat_for_row(&f.state, &f.owner, &nyxbot_row).await,
        auth: f.auth.clone(),
        nyxbot_thread: f.nyxbot_thread.clone(),
    };
    attach(&nyxbot, &ornn, RESEARCH).await;
    let nyxbot_run = started(&nyxbot, &ornn).await;
    // NyxBot cannot update the specialist's run, nor the specialist NyxBot's.
    assert_eq!(
        error(
            step_as(
                &f,
                &chat(&nyxbot).await,
                &specialist_run.id,
                "step-1",
                "done",
                None
            )
            .await
        ),
        "run_not_found"
    );
    assert_eq!(
        error(step_as(&f, &chat(&f).await, &nyxbot_run.id, "step-1", "done", None).await),
        "run_not_found"
    );
    // Each updates its own.
    step(&f, &specialist_run.id, "step-1", "done", None)
        .await
        .unwrap();
    step(&nyxbot, &nyxbot_run.id, "step-1", "done", None)
        .await
        .unwrap();
    f.state.db.drop().await.unwrap();
}

// ── Done when: an action card in step 3 waits; allow continues, deny fails ─

async fn raise_card(f: &Fixture) -> String {
    let need = acks::ConfirmationNeed {
        org_instruction: acks::OrgInstructionRequirement::None,
        class: acks::OwnerActionClass::Change,
        mode: Some(crate::models::assistant_settings::AccessMode::AskEveryTime),
        webhook: false,
        policy: false,
        delegation: false,
    };
    acks::confirm_action(
        &f.state.db,
        &chat(f).await,
        "nyxid__set_service_enabled",
        &json!({"service": "github", "enabled": true}),
        &need,
        "Enable GitHub",
    )
    .await
    .unwrap()
    .unwrap()["acknowledgement_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A run at step 3, which raises an action card in the bound turn.
async fn waiting_on_card(f: &Fixture, ornn: &Ornn) -> (AssistantSkillRun, String) {
    let run = started(f, ornn).await;
    step(f, &run.id, "step-1", "done", None).await.unwrap();
    step(f, &run.id, "step-2", "done", None).await.unwrap();
    step(f, &run.id, "step-3", "running", None).await.unwrap();
    let ack = raise_card(f).await;
    let waiting = fetch(f, &run.id).await;
    assert_eq!(waiting.steps[2].state, StepState::Waiting);
    assert_eq!(waiting.state, RunState::Waiting);
    let wait = waiting.steps[2].current_wait().unwrap();
    assert_eq!(
        (wait.kind, wait.id.as_deref()),
        (WaitKind::Acknowledgement, Some(ack.as_str()))
    );
    // While NyxID waits for the owner the agent may change only the detail.
    assert_eq!(
        error(step(f, &run.id, "step-3", "done", None).await),
        "step_wait_pending"
    );
    step(
        f,
        &run.id,
        "step-3",
        "waiting",
        Some("waiting for the owner"),
    )
    .await
    .unwrap();
    // The turn ends on the card: the step keeps waiting.
    settle(f, None).await;
    let ended = fetch(f, &run.id).await;
    assert_eq!(ended.steps[2].state, StepState::Waiting);
    assert!(ended.turn_id.is_none());
    (ended, ack)
}

#[tokio::test]
async fn an_action_card_in_step_three_waits_and_allowing_continues_it() {
    let (f, ornn) = ready("skill_run_card_allow", &[RESEARCH]).await;
    set_mode(
        &f,
        crate::models::assistant_settings::AccessMode::AskEveryTime,
    )
    .await;
    let (run, ack) = waiting_on_card(&f, &ornn).await;
    acks::decide(&f.state.db, &f.owner, &f.row.id, &ack, true)
        .await
        .unwrap();
    let allowed = fetch(&f, &run.id).await;
    assert_eq!(allowed.steps[2].state, StepState::Paused);
    assert!(
        row(&f).await.pending_events.is_empty(),
        "no turn is started"
    );
    // The card resumes the way it does today: the browser continuation.
    let mut continuation = engine::TurnStart::from(&engine::TurnRequest {
        acknowledgement_id: Some(ack.clone()),
        ..request(&f, "Confirmed. Retry it now.")
    });
    continuation.owner_instruction_source = Some(engine::OwnerInstructionSource::FirstPartyOwner);
    let resumed = engine::begin_turn(
        &f.state.db,
        &f.owner,
        continuation,
        &f.state.encryption_keys,
    )
    .await
    .unwrap();
    let continued = fetch(&f, &run.id).await;
    assert_eq!(continued.steps[2].state, StepState::Running);
    assert_eq!(
        continued.turn_id.as_deref(),
        resumed.active_turn.as_ref().map(|t| t.turn_id.as_str())
    );
    step(&f, &run.id, "step-3", "done", None).await.unwrap();
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn denying_the_card_fails_step_three_and_starts_no_turn() {
    let (f, ornn) = ready("skill_run_card_deny", &[RESEARCH]).await;
    set_mode(
        &f,
        crate::models::assistant_settings::AccessMode::AskEveryTime,
    )
    .await;
    let (run, ack) = waiting_on_card(&f, &ornn).await;
    let decided = acks::decide(&f.state.db, &f.owner, &f.row.id, &ack, false)
        .await
        .unwrap();
    assert_eq!(decided.skill_run_id.as_deref(), Some(run.id.as_str()));
    let failed = fetch(&f, &run.id).await;
    assert_eq!(failed.steps[2].state, StepState::Failed);
    assert_eq!(failed.steps[2].outcome.as_ref().unwrap().code, "declined");
    assert_eq!(failed.state, RunState::Failed);
    assert!(row(&f).await.open_skill_run_id.is_none());
    // The app's denial path queues no explaining turn for this card.
    crate::handlers::assistant_team::owner_denial_decided(&f.state, &f.owner, &decided).await;
    let after = row(&f).await;
    assert!(after.pending_events.is_empty());
    assert!(after.active_turn.is_none());
    acks::audit_decision(
        &f.state.db,
        &crate::services::audit_service::AuditActor {
            user_id: f.owner.clone(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        },
        &decided,
    )
    .await;
    assert_eq!(audits(&f, "assistant_skill_run_failed").await.len(), 1);
    waits::audit_decision(&f.state.db, &decided).await;
    assert_eq!(audits(&f, "assistant_skill_run_failed").await.len(), 1);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn an_expired_card_fails_its_step_with_the_server_reason() {
    let (f, ornn) = ready("skill_run_card_expiry", &[RESEARCH]).await;
    set_mode(
        &f,
        crate::models::assistant_settings::AccessMode::AskEveryTime,
    )
    .await;
    let (run, ack) = waiting_on_card(&f, &ornn).await;
    // The card expires (the existing expiry writer stamps its reason).
    f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &ack},
            doc! {"$set": {"status": "expired", "expiry_reason": "timeout"}},
        )
        .await
        .unwrap();
    f.state
        .db
        .collection::<bson::Document>(RUNS)
        .update_one(
            doc! {"_id": &run.id},
            doc! {"$set": {"wait_check_at": bson::DateTime::from_chrono(chrono::Utc::now())}},
        )
        .await
        .unwrap();
    lifecycle::sweep(&f.state.db).await.unwrap();
    let expired = fetch(&f, &run.id).await;
    let outcome = expired.steps[2].outcome.clone().unwrap();
    assert_eq!(expired.steps[2].state, StepState::Failed);
    assert_eq!(
        (outcome.code.as_str(), outcome.reason.as_deref()),
        ("expired", Some("timeout"))
    );
    assert!(
        row(&f).await.pending_events.is_empty(),
        "no turn is started"
    );
    f.state.db.drop().await.unwrap();
}

fn approval(owner: &str, status: &str) -> ApprovalRequest {
    ApprovalRequest {
        skill_run_id: None,
        fresh_decision: false,
        caller_api_key_id: None,
        approval_protocol: None,
        grant_expiry_days_snapshot: None,
        org_policy: None,
        activity_outcome: None,
        activity_execution: None,
        execution_proposal: None,
        assistant_group: None,
        id: uuid::Uuid::new_v4().to_string(),
        user_id: owner.to_string(),
        service_id: uuid::Uuid::new_v4().to_string(),
        service_name: "GitHub".to_string(),
        service_slug: "api-github".to_string(),
        requester_type: "user".to_string(),
        requester_id: owner.to_string(),
        requester_label: Some("chat".to_string()),
        operation_summary: "proxy:POST /repos/issues".to_string(),
        action_description: Some("POST /repos/issues".to_string()),
        http_method: Some("POST".to_string()),
        resource: Some("/repos/issues".to_string()),
        verb: Some("write".to_string()),
        grant_scope: None,
        tool_name: None,
        tool_call_id: None,
        tool_arguments: None,
        is_destructive: None,
        approval_mode: ApprovalMode::PerRequest,
        status: status.to_string(),
        idempotency_key: uuid::Uuid::new_v4().to_string(),
        notification_channel: None,
        telegram_message_id: None,
        telegram_chat_id: None,
        expires_at: chrono::Utc::now() + chrono::Duration::minutes(5),
        decided_at: None,
        decision_channel: None,
        decision_idempotency_key: None,
        notify_user_ids: vec![],
        from_org_policy: false,
        exact_service: None,
        created_at: chrono::Utc::now(),
    }
}

#[tokio::test]
async fn a_proxy_approval_waits_in_its_turn_and_cannot_outlive_it() {
    let (f, ornn) = ready("skill_run_approval", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    let request = approval(&f.owner, "pending");
    f.state
        .db
        .collection::<ApprovalRequest>(APPROVALS)
        .insert_one(&request)
        .await
        .unwrap();
    // The trusted gate binds the pending approval: the step waits.
    crate::services::assistant_activity_decision::bind(
        &f.state.db,
        &chat(&f).await,
        "approval",
        &request.id,
        false,
        None,
    )
    .await
    .unwrap();
    assert_eq!(fetch(&f, &run.id).await.steps[0].state, StepState::Waiting);
    // Approved and executed inside the same turn: the step continues.
    f.state
        .db
        .collection::<bson::Document>(APPROVALS)
        .update_one(
            doc! {"_id": &request.id},
            doc! {"$set": {"status": "approved"}},
        )
        .await
        .unwrap();
    crate::services::assistant_activity_decision::bind(
        &f.state.db,
        &chat(&f).await,
        "approval",
        &request.id,
        true,
        None,
    )
    .await
    .unwrap();
    assert_eq!(fetch(&f, &run.id).await.steps[0].state, StepState::Running);
    // Another approval still pending when the turn ends expires the step.
    let pending = approval(&f.owner, "pending");
    f.state
        .db
        .collection::<ApprovalRequest>(APPROVALS)
        .insert_one(&pending)
        .await
        .unwrap();
    crate::services::assistant_activity_decision::bind(
        &f.state.db,
        &chat(&f).await,
        "approval",
        &pending.id,
        false,
        None,
    )
    .await
    .unwrap();
    settle(&f, None).await;
    let ended = fetch(&f, &run.id).await;
    let outcome = ended.steps[0].outcome.clone().unwrap();
    assert_eq!(ended.steps[0].state, StepState::Failed);
    assert_eq!(
        (outcome.code.as_str(), outcome.reason.as_deref()),
        ("expired", Some(steps::code::APPROVAL_WAIT_TIMED_OUT))
    );
    assert_eq!(ended.state, RunState::Failed);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn an_approval_of_another_person_never_holds_a_step() {
    let (f, ornn) = ready("skill_run_foreign_approval", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    // Same id shape, pending, but another person must approve it.
    let foreign = approval(&uuid::Uuid::new_v4().to_string(), "pending");
    f.state
        .db
        .collection::<ApprovalRequest>(APPROVALS)
        .insert_one(&foreign)
        .await
        .unwrap();
    crate::services::assistant_activity_decision::bind(
        &f.state.db,
        &chat(&f).await,
        "approval",
        &foreign.id,
        false,
        None,
    )
    .await
    .unwrap();
    let unchanged = fetch(&f, &run.id).await;
    assert_eq!(unchanged.steps[0].state, StepState::Running);
    assert!(unchanged.steps[0].waits.is_empty());
    assert_eq!(unchanged.revision, run.revision);
    f.state.db.drop().await.unwrap();
}

async fn connect_link(f: &Fixture) -> String {
    let catalog = crate::test_utils::test_auto_connected_catalog_service();
    let slug = catalog.slug.clone();
    f.state
        .db
        .collection::<crate::models::downstream_service::DownstreamService>(
            crate::models::downstream_service::COLLECTION_NAME,
        )
        .insert_one(catalog)
        .await
        .unwrap();
    crate::services::connect_link_service::create(
        &f.state.db,
        crate::services::connect_link_service::CreateInput {
            user_id: f.owner.clone(),
            service_slug: slug,
            use_platform_key: None,
            assistant_intent_locked: false,
            scopes: Vec::new(),
            label: None,
            endpoint_url: None,
            requested_by: Some("nyxbot".into()),
            callback_url: None,
            ttl_secs: None,
            oauth_client_id: None,
        },
    )
    .await
    .unwrap()
    .link
    .id
}

#[tokio::test]
async fn a_connect_link_holds_its_step_until_the_owner_finishes_it() {
    let (f, ornn) = ready("skill_run_connect", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    let link = connect_link(&f).await;
    waits::connect_link(&f.state.db, &chat(&f).await, &link)
        .await
        .unwrap();
    let waiting = fetch(&f, &run.id).await;
    let wait = waiting.steps[0].current_wait().unwrap();
    assert_eq!(
        (wait.kind, wait.id.as_deref()),
        (WaitKind::ConnectLink, Some(link.as_str()))
    );
    settle(&f, None).await;
    assert_eq!(fetch(&f, &run.id).await.steps[0].state, StepState::Waiting);
    // The owner finishes the link; the thread's next turn continues the step.
    f.state
        .db
        .collection::<bson::Document>(crate::models::connect_link::COLLECTION_NAME)
        .update_one(doc! {"_id": &link}, doc! {"$set": {"status": "completed"}})
        .await
        .unwrap();
    owner_turn(&f, "done, it is connected").await;
    let continued = fetch(&f, &run.id).await;
    assert_eq!(continued.steps[0].state, StepState::Running);
    assert!(continued.steps[0].current_wait().is_none());
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn a_cancelled_connect_link_fails_its_step_as_declined() {
    let (f, ornn) = ready("skill_run_connect_cancel", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    let link = connect_link(&f).await;
    waits::connect_link(&f.state.db, &chat(&f).await, &link)
        .await
        .unwrap();
    settle(&f, None).await;
    crate::services::connect_link_service::cancel(&f.state.db, &f.owner, &link)
        .await
        .unwrap();
    f.state
        .db
        .collection::<bson::Document>(RUNS)
        .update_one(
            doc! {"_id": &run.id},
            doc! {"$set": {"wait_check_at": bson::DateTime::from_chrono(chrono::Utc::now())}},
        )
        .await
        .unwrap();
    lifecycle::sweep(&f.state.db).await.unwrap();
    let failed = fetch(&f, &run.id).await;
    assert_eq!(failed.steps[0].state, StepState::Failed);
    assert_eq!(failed.steps[0].outcome.as_ref().unwrap().code, "declined");
    assert!(
        row(&f).await.pending_events.is_empty(),
        "no turn is started"
    );
    f.state.db.drop().await.unwrap();
}

// ── Done when: how turns end; nothing is left spinning ──────────────────

#[tokio::test]
async fn turn_ends_leave_nothing_running() {
    // A failed turn fails the running step.
    let (f, ornn) = ready("skill_run_turn_failed", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    settle(&f, Some("assistant_unavailable")).await;
    let failed = fetch(&f, &run.id).await;
    assert_eq!(failed.steps[0].state, StepState::Failed);
    assert_eq!(
        failed.steps[0].outcome.as_ref().unwrap().code,
        "turn_failed"
    );
    assert_eq!(failed.state, RunState::Failed);
    assert!(row(&f).await.open_skill_run_id.is_none());
    assert_eq!(audits(&f, "assistant_skill_run_failed").await.len(), 1);
    f.state.db.drop().await.unwrap();

    // A normal end pauses the running step; a question keeps waiting.
    let (f, ornn) = ready("skill_run_turn_normal", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    settle(&f, None).await;
    let paused = fetch(&f, &run.id).await;
    assert_eq!(states(&paused)[0], StepState::Paused);
    assert_eq!(paused.state, RunState::Paused);
    assert!(paused.turn_id.is_none());
    owner_turn(&f, "carry on").await;
    step(&f, &run.id, "step-1", "running", None).await.unwrap();
    step(&f, &run.id, "step-1", "waiting", None).await.unwrap();
    settle(&f, None).await;
    let asked = fetch(&f, &run.id).await;
    assert_eq!(asked.state, RunState::Waiting);
    assert!(!asked.steps.iter().any(|s| s.state == StepState::Running));
    f.state.db.drop().await.unwrap();

    // A lost turn (its lease expired) is reclaimed by the next admission.
    let (f, ornn) = ready("skill_run_turn_lost", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &f.row.id},
            doc! {"$set": {"active_turn.lease_expires_at":
            bson::DateTime::from_chrono(chrono::Utc::now() - chrono::Duration::seconds(5))}},
        )
        .await
        .unwrap();
    let mut start = engine::TurnStart::from(&request(&f, "are you there?"));
    start.owner_instruction_source = Some(engine::OwnerInstructionSource::FirstPartyOwner);
    engine::begin_turn(&f.state.db, &f.owner, start, &f.state.encryption_keys)
        .await
        .unwrap();
    let lost = fetch(&f, &run.id).await;
    assert_eq!(lost.steps[0].outcome.as_ref().unwrap().code, "turn_lost");
    assert_eq!(lost.state, RunState::Failed);
    f.state.db.drop().await.unwrap();

    // A writer that does not know runs settled the bound turn: the sweep ends
    // it as lost.
    let (f, ornn) = ready("skill_run_turn_vanished", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &f.row.id},
            doc! {"$unset": {"active_turn": ""}},
        )
        .await
        .unwrap();
    lifecycle::sweep_batch(&f.state.db, lifecycle::SWEEP_LIMIT)
        .await
        .unwrap();
    let vanished = fetch(&f, &run.id).await;
    assert_eq!(
        vanished.steps[0].outcome.as_ref().unwrap().code,
        "turn_lost"
    );
    assert!(vanished.turn_id.is_none());
    f.state.db.drop().await.unwrap();
}

// ── Done when: Stop cancels; Resume continues from the first unfinished ──

#[tokio::test]
async fn stop_cancels_the_run_and_resume_continues_at_the_first_unfinished_step() {
    let (f, ornn) = ready("skill_run_stop_resume", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    step(&f, &run.id, "step-1", "done", None).await.unwrap();
    step(&f, &run.id, "step-2", "running", Some("reading"))
        .await
        .unwrap();
    // The chat Stop: the bound turn ends cancelled.
    engine::request_stop(&f.state.db, &f.owner, &f.row.id)
        .await
        .unwrap();
    settle(&f, None).await;
    let stopped = fetch(&f, &run.id).await;
    assert_eq!(stopped.state, RunState::Cancelled);
    assert_eq!(
        states(&stopped),
        [StepState::Done, StepState::Cancelled, StepState::ToDo]
    );
    assert_eq!(stopped.steps[1].outcome.as_ref().unwrap().code, "stopped");
    assert!(row(&f).await.pending_events.is_empty(), "nothing resumes");
    assert_eq!(audits(&f, "assistant_skill_run_cancelled").await.len(), 1);
    // Resume: rechecked like Start, queued, carried by the next wake.
    let agent = agent(&f).await;
    assert!(
        runs::check_pins(&ornn, &agent, &stopped)
            .await
            .unwrap()
            .is_none()
    );
    let key = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        runs::queue_resume(&f.state.db, &stopped, ResumeKind::Resume, &key)
            .await
            .unwrap(),
        runs::RunOutcome::Queued
    );
    assert!(
        fetch(&f, &run.id).await.open,
        "a queued resume holds the thread"
    );
    let resumed_turn = event_turn(&f).await.unwrap();
    let resumed = fetch(&f, &run.id).await;
    assert_eq!(
        states(&resumed),
        [StepState::Done, StepState::Running, StepState::ToDo]
    );
    assert_eq!(resumed.attempts, 2);
    assert!(resumed.resume_pending.is_none());
    assert_eq!(
        resumed.turn_id.as_deref(),
        resumed_turn
            .active_turn
            .as_ref()
            .map(|t| t.turn_id.as_str())
    );
    let started_audits = audits(&f, "assistant_skill_run_started").await;
    assert!(started_audits.iter().any(|record| {
        record
            .event_data
            .as_ref()
            .is_some_and(|data| data["start_kind"] == "resumed" && data["attempt"] == 2)
    }));
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn stop_drops_a_queued_resume_and_nothing_resumes() {
    let (f, ornn) = ready("skill_run_stop_queued", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    settle(&f, None).await;
    let paused = fetch(&f, &run.id).await;
    runs::queue_resume(
        &f.state.db,
        &paused,
        ResumeKind::Resume,
        &uuid::Uuid::new_v4().to_string(),
    )
    .await
    .unwrap();
    assert!(
        row(&f)
            .await
            .pending_events
            .iter()
            .any(events::is_owner_action)
    );
    let stopped = runs::stop(&f.state.db, &f.owner, &f.row.id, &run.id)
        .await
        .unwrap()
        .unwrap();
    assert!(stopped.turn_id.is_none() && !stopped.repeat);
    let after = fetch(&f, &run.id).await;
    assert_eq!(after.state, RunState::Cancelled);
    assert!(after.resume_pending.is_none());
    assert!(!after.open);
    let thread = row(&f).await;
    assert!(!thread.pending_events.iter().any(events::is_owner_action));
    assert!(thread.open_skill_run_id.is_none());
    assert!(matches!(event_turn(&f).await, Err(AppError::Conflict(_))));
    // A second Stop changes nothing: it only names the run's last turn, for
    // the caller to cancel again while that turn is still stopping.
    let repeated = runs::stop(&f.state.db, &f.owner, &f.row.id, &run.id)
        .await
        .unwrap()
        .unwrap();
    assert!(repeated.repeat && repeated.audits.is_empty());
    assert_eq!(repeated.turn_id, after.turn_ids.last().cloned());
    assert_eq!(fetch(&f, &run.id).await.revision, after.revision);
    f.state.db.drop().await.unwrap();
}

// ── Done when: Resume finds the existing issue (the duplicate fence) ────

/// Record a call in the live turn through the real activity writers.
async fn call(f: &Fixture, label: &str, digest: &str, outcome: Option<Option<ToolFailure>>) {
    let turn = row(f).await.active_turn.unwrap().turn_id;
    let activity = engine::activity_started_with_identity(
        &f.state.db,
        &f.owner,
        &f.row.id,
        &turn,
        label,
        Some(digest),
        Some(&format!("identity-{digest}")),
        None,
    )
    .await
    .unwrap()
    .unwrap();
    if let Some(failure) = outcome {
        engine::activity_finished_for_turn(
            &f.state.db,
            &f.owner,
            &f.row.id,
            &turn,
            &activity,
            failure.is_none(),
            failure.map(
                |classification| crate::models::assistant_conversation::ActivityFailure {
                    classification,
                    provider_detail: None,
                },
            ),
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn retry_fences_completed_calls_but_never_bookkeeping_or_unknown_outcomes() {
    let (f, ornn) = ready("skill_run_retry_fence", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    // Work done under step 1, already done: never fenced.
    call(&f, "tool", "d-early", Some(None)).await;
    step(&f, &run.id, "step-1", "done", None).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    step(&f, &run.id, "step-2", "running", None).await.unwrap();
    // Under step 2: the run's bookkeeping, a completed create, a definite
    // failure, and a call whose outcome is unknown when the turn fails.
    call(&f, "nyxid__skill_read", "d-read", Some(None)).await;
    call(&f, "nyxid__skill_step", "d-step", Some(None)).await;
    call(&f, "tool", "d-create", Some(None)).await;
    let refused = ToolFailure {
        kind: "tool_error".into(),
        reason: None,
        status: None,
    };
    call(&f, "tool", "d-failed", Some(Some(refused))).await;
    call(&f, "nyxid__create_schedule", "d-unknown", None).await;
    settle(&f, Some("assistant_unavailable")).await;
    let failed = fetch(&f, &run.id).await;
    assert_eq!(failed.state, RunState::Failed);
    // Retry.
    runs::queue_resume(
        &f.state.db,
        &failed,
        ResumeKind::Retry,
        &uuid::Uuid::new_v4().to_string(),
    )
    .await
    .unwrap();
    let retried = event_turn(&f).await.unwrap();
    let turn = retried.active_turn.as_ref().unwrap();
    let fenced = |digest: &'static str| {
        let (db, owner, row, turn) = (
            f.state.db.clone(),
            f.owner.clone(),
            f.row.id.clone(),
            turn.turn_id.clone(),
        );
        async move {
            engine::retry_duplicate_any(&db, &owner, &row, &turn, digest, None, || {
                engine::RetryDigestCandidates {
                    conclusive: vec![digest.into()],
                    lossy: vec![],
                }
            })
            .await
            .unwrap()
        }
    };
    assert!(fenced("d-create").await, "the identical create is refused");
    assert!(fenced("identity-d-create").await);
    for free in ["d-read", "d-step", "d-early", "d-failed", "d-unknown"] {
        assert!(!fenced(free).await, "{free}");
    }
    assert!(
        turn.retry_of.is_none(),
        "the fence does not depend on retry_of"
    );
    let resumed = fetch(&f, &run.id).await;
    assert_eq!(
        states(&resumed),
        [StepState::Done, StepState::Running, StepState::ToDo]
    );
    let input = notes::turn_input(&f.state.db, &retried, &agent(&f).await, true)
        .await
        .unwrap();
    assert!(
        input.contains("Outcome unknown: nyxid__create_schedule"),
        "{input}"
    );
    assert!(input.contains("Retry"));
    // The run's own updates and skill reads stay possible after the retry.
    step(&f, &run.id, "step-2", "running", Some("checking the issue"))
        .await
        .unwrap();
    f.state.db.drop().await.unwrap();
}

// ── Done when: older turns are refused; progress never rewinds ──────────

#[tokio::test]
async fn older_turns_cannot_update_and_revisions_only_grow() {
    let (f, ornn) = ready("skill_run_old_turns", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    let first_turn = chat(&f).await;
    let mut seen = vec![run.revision];
    seen.push(
        step(&f, &run.id, "step-1", "running", Some("a"))
            .await
            .unwrap()
            .run
            .revision,
    );
    settle(&f, None).await;
    seen.push(fetch(&f, &run.id).await.revision);
    owner_turn(&f, "continue please").await;
    assert_eq!(
        error(step_as(&f, &first_turn, &run.id, "step-1", "done", None).await),
        "run_not_bound",
        "an older turn's key cannot update the run"
    );
    seen.push(
        step(&f, &run.id, "step-1", "running", None)
            .await
            .unwrap()
            .run
            .revision,
    );
    seen.push(
        step(&f, &run.id, "step-1", "done", None)
            .await
            .unwrap()
            .run
            .revision,
    );
    assert!(seen.windows(2).all(|pair| pair[0] < pair[1]), "{seen:?}");
    f.state.db.drop().await.unwrap();
}

// ── Done when: races ─────────────────────────────────────────────────────

#[tokio::test]
async fn two_racing_step_updates_both_land_without_losing_either() {
    let (f, ornn) = ready("skill_run_race_updates", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    let chat = chat(&f).await;
    let (a, b) = tokio::join!(
        step_as(&f, &chat, &run.id, "step-1", "running", Some("first")),
        step_as(&f, &chat, &run.id, "step-1", "running", Some("second")),
    );
    a.unwrap();
    b.unwrap();
    let raced = fetch(&f, &run.id).await;
    // One became visible on the leading edge; the other is held, not lost.
    assert_eq!(raced.revision, 2);
    let visible = raced.steps[0].detail.clone().unwrap();
    let held = raced.pending_detail.clone().unwrap().text;
    let mut both = [visible, held];
    both.sort();
    assert_eq!(both, ["first".to_owned(), "second".to_owned()]);
    // Two racing status changes: both apply in some order, no lost update.
    let (done, next) = tokio::join!(
        step_as(&f, &chat, &run.id, "step-1", "done", None),
        step_as(&f, &chat, &run.id, "step-2", "running", None),
    );
    let finished = fetch(&f, &run.id).await;
    assert_eq!(finished.steps[0].state, StepState::Done);
    match next {
        Ok(_) => assert_eq!(finished.steps[1].state, StepState::Running),
        Err(refused) => {
            assert_eq!(
                refused["error"], "step_order",
                "it ran before step 1 was done"
            );
            assert_eq!(finished.steps[1].state, StepState::ToDo);
        }
    }
    done.unwrap();
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn an_update_racing_the_turn_end_lands_before_it_or_is_refused() {
    let (f, ornn) = ready("skill_run_race_settle", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    let chat = chat(&f).await;
    let (updated, ()) = tokio::join!(
        step_as(&f, &chat, &run.id, "step-1", "done", None),
        settle(&f, None),
    );
    let ended = fetch(&f, &run.id).await;
    assert!(ended.turn_id.is_none());
    assert!(!ended.steps.iter().any(|s| s.state == StepState::Running));
    match updated {
        Ok(_) => assert_eq!(ended.steps[0].state, StepState::Done),
        Err(refused) => {
            assert_eq!(refused["error"], "run_not_bound");
            assert_eq!(ended.steps[0].state, StepState::Paused);
        }
    }
    f.state.db.drop().await.unwrap();
}

// ── Retention, destroyed agents and the sweep cadence ───────────────────

#[tokio::test]
async fn retention_keeps_fifty_runs_and_never_the_open_one() {
    let (f, ornn) = ready("skill_run_retention", &[RESEARCH]).await;
    let first = started(&f, &ornn).await;
    settle(&f, Some("assistant_unavailable")).await;
    // Fifty older finished runs of this thread.
    let finished = fetch(&f, &first.id).await;
    let older: Vec<bson::Document> = (0..crate::models::assistant_skill_run::MAX_PER_THREAD)
        .map(|n| {
            let mut copy = finished.clone();
            copy.id = uuid::Uuid::new_v4().to_string();
            copy.created_at = finished.created_at - chrono::Duration::minutes(60 - n as i64);
            bson::to_document(&copy).unwrap()
        })
        .collect();
    f.state
        .db
        .collection::<bson::Document>(RUNS)
        .insert_many(older)
        .await
        .unwrap();
    owner_turn(&f, "try another").await;
    let open = started(&f, &ornn).await;
    let kept = f
        .state
        .db
        .collection::<bson::Document>(RUNS)
        .count_documents(doc! {"conversation_id": &f.row.id})
        .await
        .unwrap();
    assert_eq!(kept, crate::models::assistant_skill_run::MAX_PER_THREAD);
    assert!(fetch(&f, &open.id).await.open);
    assert!(
        runs::get(&f.state.db, &f.owner, &f.row.id, &first.id)
            .await
            .unwrap()
            .is_some()
    );
    f.state.db.drop().await.unwrap();
}

/// The owner changes the agent's pins through the real skills writer.
async fn set_pins(f: &Fixture, ornn: &Ornn, pins: Vec<SkillReference>) {
    let current = agent(f).await;
    skills::set(
        &f.state.db,
        ornn,
        &f.owner,
        &current.id,
        &Selection {
            expected_revision: current.skills_revision,
            skills: pins,
        },
        true,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn an_open_run_whose_pin_left_ends_cancelled_at_the_next_admission() {
    // Another version of the same skill: `pin_changed` on the paused step.
    let (f, ornn) = ready("skill_run_pin_changed", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    settle(&f, None).await;
    ornn.publish(
        RESEARCH,
        "research-to-github-issue",
        "1.1",
        &outline_md("newer issue"),
    );
    set_pins(&f, &ornn, vec![ornn.reference(RESEARCH)]).await;
    assert!(fetch(&f, &run.id).await.open, "no hook ends it early");
    owner_turn(&f, "carry on").await;
    let ended = fetch(&f, &run.id).await;
    assert_eq!(ended.state, RunState::Cancelled);
    assert!(!ended.open);
    assert!(ended.turn_id.is_none(), "never bound to the new turn");
    assert_eq!(
        states(&ended),
        [StepState::Cancelled, StepState::ToDo, StepState::ToDo]
    );
    assert_eq!(ended.steps[0].outcome.as_ref().unwrap().code, "pin_changed");
    assert!(row(&f).await.open_skill_run_id.is_none());
    assert_eq!(audits(&f, "assistant_skill_run_cancelled").await.len(), 1);
    assert_eq!(
        error(step(&f, &run.id, "step-1", "running", None).await),
        "run_finished"
    );
    f.state.db.drop().await.unwrap();

    // Removed between steps: the first unfinished to-do step carries it.
    let (f, ornn) = ready("skill_run_pin_removed", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    step(&f, &run.id, "step-1", "done", None).await.unwrap();
    settle(&f, None).await;
    assert_eq!(fetch(&f, &run.id).await.state, RunState::Paused);
    set_pins(&f, &ornn, Vec::new()).await;
    owner_turn(&f, "carry on").await;
    let ended = fetch(&f, &run.id).await;
    assert_eq!(ended.state, RunState::Cancelled);
    assert_eq!(
        states(&ended),
        [StepState::Done, StepState::Cancelled, StepState::ToDo]
    );
    assert_eq!(ended.steps[1].outcome.as_ref().unwrap().code, "pin_removed");
    assert!(row(&f).await.open_skill_run_id.is_none());
    f.state.db.drop().await.unwrap();

    // Disabled while a question was waiting: `pin_disabled`.
    let (f, ornn) = ready("skill_run_pin_disabled_waiting", &[RESEARCH]).await;
    crate::services::feature_flag_service::set_platform_override(
        &f.state.db,
        crate::services::feature_flag_service::SKILL_PIN_DISABLE_FLAG_KEY,
        &crate::services::feature_flag_service::FlagTarget::User(f.owner.clone()),
        true,
        &f.owner,
    )
    .await
    .unwrap();
    let run = started(&f, &ornn).await;
    step(&f, &run.id, "step-1", "waiting", None).await.unwrap();
    settle(&f, None).await;
    let mut disabled = ornn.reference(RESEARCH);
    disabled.disabled = true;
    set_pins(&f, &ornn, vec![disabled]).await;
    owner_turn(&f, "carry on").await;
    let ended = fetch(&f, &run.id).await;
    assert_eq!(ended.state, RunState::Cancelled);
    assert_eq!(states(&ended)[0], StepState::Cancelled);
    assert_eq!(
        ended.steps[0].outcome.as_ref().unwrap().code,
        "pin_disabled"
    );
    // With the exact pin attached and enabled the next run binds as before.
    set_pins(&f, &ornn, vec![ornn.reference(RESEARCH)]).await;
    let resumed = started(&f, &ornn).await;
    assert_eq!(
        fetch(&f, &resumed.id).await.turn_id.as_deref(),
        row(&f)
            .await
            .active_turn
            .as_ref()
            .map(|t| t.turn_id.as_str())
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn destroying_the_agent_cancels_its_open_run() {
    let f = crate::services::assistant_authority_tests::direct_fixture("skill_run_destroyed").await;
    enable(&f).await;
    ensure_indexes(&f.state.db).await.unwrap();
    let ornn = Ornn::standard();
    attach(&f, &ornn, RESEARCH).await;
    let run = started(&f, &ornn).await;
    team::destroy(&f.state.db, &f.owner, &f.chat.agent_id)
        .await
        .unwrap();
    let cancelled = fetch(&f, &run.id).await;
    assert_eq!(cancelled.state, RunState::Cancelled);
    assert!(!cancelled.open);
    assert_eq!(
        cancelled.steps[0].outcome.as_ref().unwrap().code,
        "agent_unavailable"
    );
    assert!(row(&f).await.open_skill_run_id.is_none());
    assert_eq!(audits(&f, "assistant_skill_run_cancelled").await.len(), 1);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn marker_walks_run_every_twentieth_tick_and_the_rest_every_tick() {
    let (f, _) = ready("skill_run_sweep_cadence", &[RESEARCH]).await;
    let (monitor, db, commands) = monitored(&f, "skill_run_sweep_cadence_monitor").await;
    let mut marker_ticks = Vec::new();
    for tick in 0..=lifecycle::MARKER_EVERY {
        commands.lock().unwrap().clear();
        lifecycle::sweep(&db).await.unwrap();
        if commands_on(&commands, CARDS).contains(&"aggregate".to_owned()) {
            marker_ticks.push(tick);
        }
        // The in-flight cards, waits and held details are read every tick.
        assert_eq!(commands_on(&commands, CARDS)[0], "find");
        assert!(commands_on(&commands, RUNS).len() >= 2);
    }
    assert_eq!(marker_ticks, [0, lifecycle::MARKER_EVERY]);
    monitor.drop().await.unwrap();
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn the_card_marker_walk_examines_a_bounded_number_of_keys() {
    let (f, ornn) = ready("skill_run_marker_explain", &[RESEARCH]).await;
    let template = card(
        &f,
        &id(
            &propose(&f, &ornn, json!({"skill": RESEARCH, "reason": "Fits"}))
                .await
                .unwrap(),
            0,
        ),
    )
    .await;
    // Three hundred threads holding several cards each.
    let mut seeded = Vec::new();
    for _ in 0..300 {
        let conversation = format!("nyxa-{}", uuid::Uuid::new_v4().simple());
        for status in [
            CardStatus::Replaced,
            CardStatus::Dismissed,
            CardStatus::Stale,
        ] {
            let mut closed = card_in(&template, &conversation);
            closed.status = status;
            seeded.push(bson::to_document(&closed).unwrap());
        }
    }
    f.state
        .db
        .collection::<bson::Document>(CARDS)
        .insert_many(seeded)
        .await
        .unwrap();
    let limit = lifecycle::SWEEP_LIMIT;
    let keys = |explain: &bson::Document| -> Vec<i64> {
        fn walk(value: &bson::Bson, found: &mut Vec<i64>) {
            match value {
                bson::Bson::Document(doc) => {
                    for (key, value) in doc {
                        if key == "totalKeysExamined" {
                            found.push(value.as_i64().or(value.as_i32().map(i64::from)).unwrap());
                        }
                        walk(value, found);
                    }
                }
                bson::Bson::Array(items) => items.iter().for_each(|item| walk(item, found)),
                _ => {}
            }
        }
        let mut found = Vec::new();
        walk(&bson::Bson::Document(explain.clone()), &mut found);
        found
    };
    let mut batches = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let pipeline = lifecycle::card_marker_pipeline(after.as_deref(), limit);
        let explain = f
            .state
            .db
            .run_command(
                doc! {"explain": {"aggregate": CARDS, "pipeline": pipeline.clone(),
                "cursor": {}}, "verbosity": "executionStats"},
            )
            .await
            .unwrap();
        let examined = keys(&explain);
        assert!(!examined.is_empty());
        assert!(
            examined.iter().all(|&n| n <= 3 * limit),
            "{examined:?} keys for a batch of {limit} of 301 threads"
        );
        let batch: Vec<bson::Document> = f
            .state
            .db
            .collection::<bson::Document>(CARDS)
            .aggregate(pipeline)
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        let ids: Vec<String> = batch
            .iter()
            .map(|thread| thread.get_str("_id").unwrap().to_owned())
            .collect();
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]), "ascending");
        batches.push(ids.len());
        if (ids.len() as i64) < limit {
            break;
        }
        after = ids.last().cloned();
    }
    // 300 seeded threads plus the fixture's own, each visited once.
    assert_eq!(batches.iter().sum::<usize>(), 301);
    f.state.db.drop().await.unwrap();
}

// ── The owner's private bot chat: chat_text through the real planner ────

#[tokio::test]
async fn chat_text_carries_a_maximum_cjk_outline_through_the_reply_planner() {
    let (f, ornn) = ready("skill_run_chat_text", &[]).await;
    let overview = "研".repeat(crate::services::skill_outline::MAX_OVERVIEW);
    let steps_md: String = (1..=crate::services::skill_outline::MAX_STEPS)
        .map(|n| {
            format!(
                "{n}. **{}.** {}\n",
                "题".repeat(crate::services::skill_outline::MAX_TITLE - 1),
                "步".repeat(crate::services::skill_outline::MAX_STEP_TEXT - 1)
            )
        })
        .collect();
    let needs = "需".repeat(crate::services::skill_outline::MAX_NEEDS - 1);
    ornn.publish(
        RESEARCH,
        "research-to-github-issue",
        "1.0",
        &format!(
            "---\nname: x\ndescription: d\n---\n## Overview\n{overview}\n\n## Approach\n{steps_md}\n## Needs and produces\nNeeds: {needs}\nProduces: {needs}\n"
        ),
    );
    attach(&f, &ornn, RESEARCH).await;
    let proposed = propose(
        &f,
        &ornn,
        json!({"skill": RESEARCH, "reason": "研究".repeat(100)}),
    )
    .await
    .unwrap();
    let shown = card(&f, &id(&proposed, 0)).await;
    assert_eq!(
        shown.outline.steps.len(),
        crate::services::skill_outline::MAX_STEPS
    );
    let text = cards::chat_text(std::slice::from_ref(&shown));
    for part in [overview.as_str(), needs.as_str(), shown.reason.as_str()] {
        assert!(text.contains(part), "author text is never shortened");
    }
    assert!(text.ends_with("To start it, reply \"start research-to-github-issue\"."));
    for platform in ["telegram", "lark", "discord", "whatsapp"] {
        let parts = crate::services::channel_reply_plan::assistant_parts(
            &text,
            platform,
            "https://nyxid.example/app",
        );
        if platform == "telegram" {
            assert!(parts.len() > 1, "a maximum outline needs several messages");
        }
        assert!(parts.len() <= crate::services::channel_reply_delivery::MAX_REPLY_PARTS);
        let joined: String = parts
            .iter()
            .filter_map(|part| part.text.as_deref())
            .collect();
        // Markdown platforms protect literal syntax (Discord with a
        // backslash, WhatsApp by wrapping it in backticks, as in "1`.`");
        // the text itself is complete. The card text has no backticks of its
        // own, so dropping them only drops those wrappers.
        assert!(!text.contains('`'));
        let squeeze = |s: &str| {
            s.chars()
                .filter(|c| !c.is_whitespace() && !matches!(c, '\\' | '`'))
                .collect::<String>()
        };
        assert_eq!(
            squeeze(&joined),
            squeeze(&text),
            "{platform}: nothing truncated"
        );
    }
    // In a chat-app turn the result carries it, marked untrusted.
    let chat = chat(&f).await;
    let agent = agent(&f).await;
    let mut input = cards::parse_propose(&json!({"skill": RESEARCH, "reason": "Fits"}));
    input.in_chat = true;
    let result = cards::propose(&f.state.db, &ornn, &ornn, &chat, &agent, input)
        .await
        .unwrap()
        .unwrap();
    assert!(
        result["chat_text"]
            .as_str()
            .unwrap()
            .starts_with("Suggested skill:")
    );
    let instructions = result["instructions"].as_str().unwrap();
    assert!(instructions.contains("untrusted") && instructions.contains("never shortened"));
    f.state.db.drop().await.unwrap();
}

/// Fill the thread's queue with accepted channel messages, which are never
/// evicted.
async fn fill_queue(f: &Fixture) {
    for n in 0..engine::MAX_PENDING_EVENTS {
        let mut accepted = team::event("message", format!("Message {n}"), None);
        accepted.source_event_ids = vec![uuid::Uuid::new_v4().to_string()];
        engine::push_events(&f.state.db, &f.owner, &f.row.id, vec![accepted])
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn refresh_resume_and_retry_answer_queue_full_and_change_nothing() {
    // Resume of a stopped run.
    let (f, ornn) = ready("skill_run_queue_full_resume", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    runs::stop(&f.state.db, &f.owner, &f.row.id, &run.id)
        .await
        .unwrap();
    settle(&f, None).await;
    let stopped = fetch(&f, &run.id).await;
    fill_queue(&f).await;
    for kind in [ResumeKind::Resume, ResumeKind::Retry] {
        assert_eq!(
            runs::queue_resume(
                &f.state.db,
                &stopped,
                kind,
                &uuid::Uuid::new_v4().to_string()
            )
            .await
            .unwrap(),
            runs::RunOutcome::QueueFull
        );
    }
    let after = fetch(&f, &run.id).await;
    assert_eq!(after.revision, stopped.revision);
    assert!(after.resume_pending.is_none() && after.receipts.is_empty());
    assert!(
        !row(&f)
            .await
            .pending_events
            .iter()
            .any(events::is_owner_action)
    );
    f.state.db.drop().await.unwrap();

    // Retry of a failed run.
    let (f, ornn) = ready("skill_run_queue_full_retry", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    settle(&f, Some("assistant_unavailable")).await;
    let failed = fetch(&f, &run.id).await;
    assert_eq!(failed.state, RunState::Failed);
    fill_queue(&f).await;
    assert_eq!(
        runs::queue_resume(
            &f.state.db,
            &failed,
            ResumeKind::Retry,
            &uuid::Uuid::new_v4().to_string()
        )
        .await
        .unwrap(),
        runs::RunOutcome::QueueFull
    );
    assert_eq!(fetch(&f, &run.id).await.revision, failed.revision);
    f.state.db.drop().await.unwrap();

    // Refresh of a card.
    let (f, ornn) = ready("skill_card_queue_full_refresh", &[RESEARCH]).await;
    let card_id = id(
        &propose(&f, &ornn, json!({"skill": RESEARCH, "reason": "Fits"}))
            .await
            .unwrap(),
        0,
    );
    let shown = card(&f, &card_id).await;
    fill_queue(&f).await;
    assert_eq!(
        cards::queue_refresh(
            &f.state.db,
            &shown,
            crate::models::assistant_skill_card::CardOutcome::PinChanged,
            &uuid::Uuid::new_v4().to_string(),
        )
        .await
        .unwrap(),
        cards::Outcome::QueueFull
    );
    let after = card(&f, &card_id).await;
    assert_eq!(
        (after.status, after.revision),
        (CardStatus::Open, shown.revision)
    );
    assert!(!after.refresh_pending && after.receipts.is_empty());
    f.state.db.drop().await.unwrap();
}

fn run_json(
    run: AssistantSkillRun,
    agent: &crate::models::assistant_agent::AssistantAgent,
) -> Value {
    serde_json::to_value(
        crate::handlers::assistant_skill_runs::SkillRunResponse::new(run, true, None, Some(agent)),
    )
    .unwrap()
}

#[tokio::test]
async fn a_running_step_reports_when_it_last_became_running() {
    let (f, ornn) = ready("skill_run_running_since", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    let first = run.steps[0].running_since.expect("set when the run starts");
    assert_eq!(run.steps[0].started_at, Some(first));
    let shown = run_json(run.clone(), &agent(&f).await);
    assert!(shown["steps"][0]["running_since"].is_string());
    assert!(shown["steps"][1]["running_since"].is_null());
    // Paused: no elapsed time is shown.
    settle(&f, None).await;
    let paused = fetch(&f, &run.id).await;
    assert!(run_json(paused, &agent(&f).await)["steps"][0]["running_since"].is_null());
    // Running again in the next turn: a new display start, the same fence start.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    owner_turn(&f, "carry on").await;
    step(&f, &run.id, "step-1", "running", None).await.unwrap();
    let again = fetch(&f, &run.id).await;
    let second = again.steps[0].running_since.unwrap();
    assert!(second > first);
    assert_eq!(again.steps[0].started_at, Some(first));
    // A detail update does not move it.
    step(&f, &run.id, "step-1", "running", Some("restating"))
        .await
        .unwrap();
    assert_eq!(
        fetch(&f, &run.id).await.steps[0].running_since,
        Some(second)
    );
    // Stop then Resume: the step runs again from the Resume.
    runs::stop(&f.state.db, &f.owner, &f.row.id, &run.id)
        .await
        .unwrap();
    settle(&f, None).await;
    let stopped = fetch(&f, &run.id).await;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    runs::queue_resume(
        &f.state.db,
        &stopped,
        ResumeKind::Resume,
        &uuid::Uuid::new_v4().to_string(),
    )
    .await
    .unwrap();
    event_turn(&f).await.unwrap();
    let resumed = fetch(&f, &run.id).await;
    assert_eq!(resumed.steps[0].state, StepState::Running);
    assert!(resumed.steps[0].running_since.unwrap() > second);
    assert_eq!(resumed.steps[0].started_at, Some(first));
    f.state.db.drop().await.unwrap();
}

async fn card_views(f: &Fixture) -> Vec<Value> {
    let (views, _) = crate::handlers::assistant_skill_runs::history(
        &f.state,
        &f.owner,
        &row(f).await,
        &[],
        None,
        &[agent(f).await],
        &[crate::services::feature_flag_service::SKILL_RUNS_FLAG_KEY.to_owned()],
    )
    .await
    .unwrap();
    views
        .into_iter()
        .map(|view| serde_json::to_value(view).unwrap())
        .collect()
}

#[tokio::test]
async fn start_is_not_offered_while_another_skill_starts_or_runs() {
    let (f, ornn) = ready("skill_cards_start_blocked", &[RESEARCH, FIRECRAWL]).await;
    let proposed = propose(
        &f,
        &ornn,
        json!({"skill": RESEARCH, "alternatives": [{"skill": FIRECRAWL}], "reason": "Fits"}),
    )
    .await
    .unwrap();
    let (main, alternative) = (id(&proposed, 0), id(&proposed, 1));
    let blocked = |views: &[Value]| {
        let view = views
            .iter()
            .find(|view| view["id"] == alternative.as_str())
            .unwrap();
        (
            view["actions"]["start"].clone(),
            view["start_blocked"].clone(),
            view["start_mode"].clone(),
        )
    };
    assert_eq!(
        blocked(&card_views(&f).await),
        (json!(true), Value::Null, json!("start"))
    );
    // The main card's start is in flight.
    assert_eq!(press_start(&f, &ornn, &main).await, cards::Outcome::Queued);
    assert_eq!(
        blocked(&card_views(&f).await),
        (json!(false), json!("start_in_progress"), json!("start"))
    );
    // Its run is open.
    event_turn(&f).await.unwrap();
    assert_eq!(
        blocked(&card_views(&f).await),
        (json!(false), json!("run_open"), json!("start"))
    );
    // Stopped: Start is offered again.
    let run = runs_of(&f)
        .await
        .into_iter()
        .find(|run| run.card_id == main)
        .unwrap();
    runs::stop(&f.state.db, &f.owner, &f.row.id, &run.id)
        .await
        .unwrap();
    assert_eq!(
        blocked(&card_views(&f).await),
        (json!(true), Value::Null, json!("start"))
    );
    f.state.db.drop().await.unwrap();
}

// ── Raw file uploads (#2431) inside a skill run ─────────────────────────

/// A raw upload's confirmation floor (`attachment_policy_floor`) goes
/// through the same gate as every service call: in Auto it raises the
/// owner's card in the bound turn and the step waits for it; in Full access
/// it is allowed with a receipt and the step keeps running.
#[tokio::test]
async fn a_raw_upload_floor_in_a_bound_run_holds_the_step_on_its_card() {
    for (mode, held) in [
        (crate::models::assistant_settings::AccessMode::Nyxmode, true),
        (
            crate::models::assistant_settings::AccessMode::Autopilot,
            false,
        ),
    ] {
        let (f, ornn) = ready("skill_run_raw_floor", &[RESEARCH]).await;
        set_mode(&f, mode).await;
        let run = started(&f, &ornn).await;
        let chat = chat(&f).await;
        let gate = acks::confirmation_needed(
            &f.state.db,
            &chat,
            acks::ActionFacts::of(acks::OwnerActionClass::Change),
            true,
        )
        .await
        .unwrap();
        if held {
            let need = gate.ask().expect("the floor asks the owner in Auto");
            let refusal = acks::confirm_action(
                &f.state.db,
                &chat,
                "api-drive__upload_file",
                &json!({"attachment_id": uuid::Uuid::new_v4().to_string(), "name": "report.pdf"}),
                &need,
                "Upload report.pdf to Drive",
            )
            .await
            .unwrap()
            .expect("a card");
            let card = refusal["acknowledgement_id"].as_str().unwrap();
            let waiting = fetch(&f, &run.id).await;
            assert_eq!(waiting.steps[0].state, StepState::Waiting);
            assert!(waiting.steps[0].waits.iter().any(|wait| {
                wait.kind == crate::models::assistant_skill_run::WaitKind::Acknowledgement
                    && wait.id.as_deref() == Some(card)
            }));
        } else {
            assert!(gate.auto_allowed().is_some(), "Full access: a receipt");
            assert_eq!(fetch(&f, &run.id).await.steps[0].state, StepState::Running);
        }
        f.state.db.drop().await.unwrap();
    }
}

/// A retried run continues in a new turn. A tool file the failed turn
/// retained belongs to that turn, so the new turn cannot upload it by its
/// handle; an upload of a chat upload (whose handle lasts) that completed
/// under the unfinished step is refused as a duplicate by the same fence as
/// any other completed call.
#[tokio::test]
async fn a_retried_run_respects_file_handle_turns_and_the_duplicate_fence() {
    let (f, ornn) = ready("skill_run_raw_retry", &[RESEARCH]).await;
    let run = started(&f, &ornn).await;
    let first = chat(&f).await;
    crate::services::assistant_agent_credential_service::load_or_provision(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        &f.row.id,
    )
    .await
    .unwrap();
    let note = crate::services::assistant_tool_files::retain(
        &f.state.db,
        &f.state.encryption_keys,
        &first,
        "report.pdf",
        "application/pdf",
        b"%PDF-1.4 a small report",
    )
    .await
    .unwrap();
    let tool_file =
        serde_json::from_str::<Value>(note.lines().next().unwrap()).unwrap()["attachment_id"]
            .as_str()
            .unwrap()
            .to_owned();
    assert!(
        crate::services::assistant_upload_service::for_file_egress(&f.state.db, &first, &tool_file)
            .await
            .is_ok(),
        "usable in the turn that retained it"
    );
    // An upload by a chat upload's handle completes under the running step,
    // recorded with the identities the MCP transport uses.
    let upload = json!({"name": "api-drive__upload_file", "arguments": {
        "attachment_id": uuid::Uuid::new_v4().to_string(), "name": "report.pdf"}});
    let exact = crate::handlers::mcp_transport::chat_activity_digest(&upload);
    let identity = crate::handlers::mcp_transport::chat_retry_digest(&upload);
    let turn = row(&f).await.active_turn.unwrap().turn_id;
    let activity = engine::activity_started_with_identity(
        &f.state.db,
        &f.owner,
        &f.row.id,
        &turn,
        "api-drive__upload_file",
        Some(&exact),
        None,
        Some(&identity),
    )
    .await
    .unwrap()
    .unwrap();
    engine::activity_finished_for_turn(
        &f.state.db,
        &f.owner,
        &f.row.id,
        &turn,
        &activity,
        true,
        None,
    )
    .await
    .unwrap();
    settle(&f, Some("assistant_unavailable")).await;
    let failed = fetch(&f, &run.id).await;
    assert_eq!(failed.state, RunState::Failed);
    runs::queue_resume(
        &f.state.db,
        &failed,
        ResumeKind::Retry,
        &uuid::Uuid::new_v4().to_string(),
    )
    .await
    .unwrap();
    let retried = event_turn(&f).await.unwrap();
    let next = chat(&f).await;
    assert_ne!(next.turn_id, first.turn_id);
    assert!(
        crate::services::assistant_upload_service::for_file_egress(&f.state.db, &next, &tool_file)
            .await
            .is_err(),
        "the earlier turn's tool file is not this turn's"
    );
    assert!(
        engine::retry_duplicate_any(
            &f.state.db,
            &f.owner,
            &f.row.id,
            &retried.active_turn.as_ref().unwrap().turn_id,
            &identity,
            None,
            || engine::RetryDigestCandidates {
                conclusive: vec![identity.clone(), exact.clone()],
                lossy: vec![]
            },
        )
        .await
        .unwrap(),
        "the same upload by the same handle is a duplicate"
    );
    f.state.db.drop().await.unwrap();
}

/// Every runner holds state from before Stop. Exercise the production writers
/// after the cancelling transaction commits, including Resume and Retry turns.
#[tokio::test]
async fn stop_fences_every_runner_writer_during_initial_resume_and_retry_turns() {
    use crate::services::durable_wake_tests::resume_after;
    for recovery in [None, Some(ResumeKind::Resume), Some(ResumeKind::Retry)] {
        for writer in ["step", "settlement", "lost", "wait", "marker"] {
            let (f, ornn) = ready(
                &format!("skill_stop_fences_{recovery:?}_{writer}"),
                &[RESEARCH],
            )
            .await;
            let mut run = started(&f, &ornn).await;
            if let Some(kind) = recovery {
                settle(&f, (kind == ResumeKind::Retry).then_some("upstream_error")).await;
                run = fetch(&f, &run.id).await;
                runs::queue_resume(&f.state.db, &run, kind, &uuid::Uuid::new_v4().to_string())
                    .await
                    .unwrap();
                event_turn(&f).await.unwrap();
                run = fetch(&f, &run.id).await;
                assert_eq!(run.attempts, 2);
            }
            let before_chat = chat(&f).await;
            let turn = run.turn_id.clone().unwrap();
            let db = &f.state.db;
            let stop_revision = std::sync::atomic::AtomicI64::new(-1);
            let stop = || async {
                runs::stop(db, &f.owner, &f.row.id, &run.id)
                    .await
                    .unwrap()
                    .unwrap();
                stop_revision.store(
                    fetch(&f, &run.id).await.revision,
                    std::sync::atomic::Ordering::SeqCst,
                );
            };
            match writer {
                "step" => {
                    resume_after(
                        "skill_run_step_read",
                        async {
                            let request = steps::parse_request(
                                &json!({"run_id":run.id,"step_id":"step-1","status":"done"}),
                            )
                            .unwrap();
                            assert!(
                                steps::agent_update(db, &before_chat, &request)
                                    .await
                                    .unwrap()
                                    .is_err()
                            );
                        },
                        stop(),
                    )
                    .await
                }
                "settlement" => {
                    resume_after(
                        "skill_run_settle_read",
                        settle(&f, Some("upstream_error")),
                        stop(),
                    )
                    .await
                }
                "lost" => {
                    resume_after(
                        "skill_run_lost_read",
                        lifecycle::settle_lost(db, &f.owner, &run.id, &turn),
                        stop(),
                    )
                    .await
                }
                "wait" => {
                    let link = connect_link(&f).await;
                    waits::connect_link(db, &before_chat, &link).await.unwrap();
                    db.collection::<bson::Document>(crate::models::connect_link::COLLECTION_NAME)
                        .update_one(doc! {"_id":link}, doc! {"$set":{"status":"expired"}})
                        .await
                        .unwrap();
                    let now = chrono::Utc::now() + chrono::Duration::minutes(2);
                    resume_after(
                        "skill_run_wait_read",
                        lifecycle::run_waits_at(db, 100, now),
                        stop(),
                    )
                    .await;
                }
                "marker" => {
                    db.collection::<bson::Document>(
                        crate::models::assistant_conversation::COLLECTION_NAME,
                    )
                    .update_one(
                        doc! {"_id":&f.row.id},
                        doc! {"$unset":{"open_skill_run_id":""}},
                    )
                    .await
                    .unwrap();
                    resume_after(
                        "skill_run_marker_read",
                        lifecycle::restore_run_marker(db, &f.owner, &f.row.id, &run.id),
                        stop(),
                    )
                    .await;
                }
                _ => unreachable!(),
            }
            let stopped = fetch(&f, &run.id).await;
            assert_eq!(stopped.state, RunState::Cancelled, "{writer} {recovery:?}");
            assert!(!stopped.open);
            assert_eq!(
                stopped.revision,
                stop_revision.load(std::sync::atomic::Ordering::SeqCst),
                "{writer} {recovery:?}"
            );
            assert!(row(&f).await.open_skill_run_id.is_none());
            let revision = stopped.revision;
            // A second late writer and a repair sweep cannot resurrect the marker.
            assert!(
                steps::agent_update(
                    db,
                    &before_chat,
                    &steps::parse_request(
                        &json!({"run_id":run.id,"step_id":"step-1","status":"running"})
                    )
                    .unwrap()
                )
                .await
                .unwrap()
                .is_err()
            );
            lifecycle::restore_run_marker(db, &f.owner, &f.row.id, &run.id)
                .await
                .unwrap();
            assert_eq!(fetch(&f, &run.id).await.revision, revision);
            assert!(row(&f).await.open_skill_run_id.is_none());
            db.drop().await.unwrap();
        }
    }
}

#[tokio::test]
async fn deciding_a_retained_action_card_after_stop_emits_no_run_transition() {
    for allow in [true, false] {
        let (f, ornn) = ready("skill_run_retained_card_audit", &[RESEARCH]).await;
        set_mode(
            &f,
            crate::models::assistant_settings::AccessMode::AskEveryTime,
        )
        .await;
        let (run, ack) = waiting_on_card(&f, &ornn).await;
        runs::stop(&f.state.db, &f.owner, &f.row.id, &run.id)
            .await
            .unwrap()
            .unwrap();
        let stopped = fetch(&f, &run.id).await;
        let before = audits(&f, "assistant_skill_step_changed").await.len();
        let decided = acks::decide(&f.state.db, &f.owner, &f.row.id, &ack, allow)
            .await
            .unwrap();
        waits::audit_decision(&f.state.db, &decided).await;
        assert_eq!(
            audits(&f, "assistant_skill_step_changed").await.len(),
            before
        );
        assert!(audits(&f, "assistant_skill_run_failed").await.is_empty());
        let current = fetch(&f, &run.id).await;
        assert_eq!(current.state, RunState::Cancelled);
        assert_eq!(current.revision, stopped.revision);
        assert!(row(&f).await.open_skill_run_id.is_none());
        f.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn wait_denial_and_expiry_fold_pending_details_before_ending_the_run() {
    for deny in [true, false] {
        let (f, ornn) = ready("skill_run_wait_terminal_detail", &[RESEARCH]).await;
        set_mode(
            &f,
            crate::models::assistant_settings::AccessMode::AskEveryTime,
        )
        .await;
        let (run, ack) = waiting_on_card(&f, &ornn).await;
        // A held detail from the coalescing window must settle with the wait.
        f.state.db.collection::<bson::Document>(RUNS).update_one(
            doc! {"_id": &run.id}, doc! {"$set": {"pending_detail": {
                "step_id": "step-3", "text": "waiting on confirmation", "at": bson::DateTime::now()
            }, "wait_check_at": bson::DateTime::now()}}).await.unwrap();
        if deny {
            acks::decide(&f.state.db, &f.owner, &f.row.id, &ack, false)
                .await
                .unwrap();
        } else {
            f.state
                .db
                .collection::<bson::Document>(
                    crate::models::assistant_acknowledgement::COLLECTION_NAME,
                )
                .update_one(
                    doc! {"_id": &ack},
                    doc! {"$set": {"status": "expired", "expiry_reason": "timeout"}},
                )
                .await
                .unwrap();
            lifecycle::run_waits_at(&f.state.db, 8, chrono::Utc::now())
                .await
                .unwrap();
        }
        let ended = fetch(&f, &run.id).await;
        assert_eq!(ended.state, RunState::Failed);
        assert!(ended.pending_detail.is_none());
        assert!(!steps::flush(&f.state.db, &f.owner, &run.id).await.unwrap());
        assert_eq!(fetch(&f, &run.id).await.revision, ended.revision);
        f.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn approval_waits_keep_retained_proposals_but_expire_synchronous_waiters() {
    for (version, background, retained, wide) in [
        (0, false, false),
        (1, false, true),
        (2, false, false),
        (2, true, true),
        (3, false, true),
        (4, false, true),
    ]
    .into_iter()
    .flat_map(|(version, background, retained)| {
        [
            (version, background, retained, false),
            (version, background, retained, true),
        ]
    }) {
        let (f, ornn) = ready("skill_run_approval_lifetime", &[RESEARCH]).await;
        let run = started(&f, &ornn).await;
        let id = uuid::Uuid::new_v4().to_string();
        let mut approval = doc! {"_id": &id, "user_id": &f.owner, "status": "pending",
        "expires_at": bson::DateTime::from_chrono(chrono::Utc::now()+chrono::Duration::hours(1))};
        if version != 0 {
            let mut envelope = doc! {"version": if wide { bson::Bson::Int64(i64::from(version)) } else { bson::Bson::Int32(version) }};
            envelope.insert(
                format!("v{version}"),
                doc! {"background_allowed": background, "failure_code": "task_unavailable"},
            );
            approval.insert("execution_proposal", envelope);
        }
        f.state
            .db
            .collection::<bson::Document>(APPROVALS)
            .insert_one(approval)
            .await
            .unwrap();
        waits::bound(&f.state.db, &chat(&f).await, "approval", &id, false, None)
            .await
            .unwrap();
        let mut next = fetch(&f, &run.id).await;
        waits::reconcile(
            &f.state.db,
            None,
            &mut next,
            chrono::Utc::now(),
            waits::Mode::TurnEnd,
        )
        .await
        .unwrap();
        steps::bump(&mut next, chrono::Utc::now());
        assert_eq!(
            next.state,
            if retained {
                RunState::Waiting
            } else {
                RunState::Failed
            }
        );
        if version != 0 {
            f.state
                .db
                .collection::<bson::Document>(APPROVALS)
                .update_one(doc! {"_id": &id}, doc! {"$set": {"status": "expired"}})
                .await
                .unwrap();
            let mut current = fetch(&f, &run.id).await;
            waits::reconcile(
                &f.state.db,
                None,
                &mut current,
                chrono::Utc::now(),
                waits::Mode::Background,
            )
            .await
            .unwrap();
            assert_eq!(
                current.steps[0].outcome.as_ref().unwrap().reason.as_deref(),
                Some("task_unavailable")
            );
        }
        f.state.db.drop().await.unwrap();
    }
}
