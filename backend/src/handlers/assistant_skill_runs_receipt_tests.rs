//! Owner-action idempotency (#2331): the card or run that accepted an
//! action keeps its key, kind and original outcome, so the same key answers
//! that outcome whatever happened since (admission, Stop, an attach failure,
//! later presses) and never moves the record or queues another event. Every
//! keyed press carries the record's revision the owner saw: a key the record
//! has no receipt for (a new key, or one evicted from the bounded receipts)
//! acts only at that exact revision, and otherwise answers `changed` with
//! nothing moved and nothing queued.

use super::*;
use crate::models::assistant_skill_card::{MAX_RECEIPTS, receipt};

async fn owner_actions_queued(h: &Harness, id: &str) -> usize {
    engine::get(&h.state.db, OWNER, id)
        .await
        .unwrap()
        .pending_events
        .iter()
        .filter(|event| events::is_owner_action(event))
        .count()
}

async fn card_now(h: &Harness, id: &str, card: &str) -> AssistantSkillCard {
    cards::get(&h.state.db, OWNER, id, card)
        .await
        .unwrap()
        .unwrap()
}

async fn turns(h: &Harness) -> usize {
    h.inputs.lock().await.len()
}

/// A replay or a `changed` answer: nothing moved, nothing queued, no turn.
async fn nothing_happened(
    h: &Harness,
    id: &str,
    card: &str,
    before: &AssistantSkillCard,
    seen: usize,
) {
    let after = card_now(h, id, card).await;
    assert_eq!(after.revision, before.revision, "the card did not move");
    assert_eq!(after.status, before.status);
    assert_eq!(owner_actions_queued(h, id).await, 0, "no event queued");
    assert!(
        engine::get(&h.state.db, OWNER, id)
            .await
            .unwrap()
            .active_turn
            .is_none()
    );
    assert_eq!(turns(h).await, seen, "no turn ran");
}

async fn refresh_with(h: &Harness, id: &str, card: &str, key: &str, revision: i64) -> Value {
    let Json(answer) = refresh(
        State(h.state.clone()),
        test_auth_user(OWNER),
        Path((id.to_owned(), card.to_owned())),
        keyed(key, revision),
    )
    .await
    .unwrap();
    serde_json::to_value(answer).unwrap()
}

/// Resume or Retry `run` with `key` at `revision`.
async fn run_action(
    h: &Harness,
    id: &str,
    run: &str,
    kind: ResumeKind,
    key: &str,
    revision: i64,
) -> AppResult<Value> {
    let path = Path((id.to_owned(), run.to_owned()));
    let answer = match kind {
        ResumeKind::Resume => {
            resume_run(
                State(h.state.clone()),
                test_auth_user(OWNER),
                path,
                keyed(key, revision),
            )
            .await
        }
        ResumeKind::Retry => {
            retry_run(
                State(h.state.clone()),
                test_auth_user(OWNER),
                path,
                keyed(key, revision),
            )
            .await
        }
    };
    answer.map(|Json(answer)| serde_json::to_value(answer).unwrap())
}

fn new_key() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// A bound run, stopped and its turn settled: Resume is offered.
async fn stopped_run(h: &Harness) -> (AssistantConversation, String) {
    let (row, run) = bound_run(h).await;
    let Json(stopped) = stop_run(
        State(h.state.clone()),
        test_auth_user(OWNER),
        Path((row.id.clone(), run.clone())),
    )
    .await
    .unwrap();
    assert_eq!(serde_json::to_value(stopped).unwrap()["outcome"], "stopped");
    settle(h, &row.id).await;
    (row, run)
}

#[tokio::test]
async fn a_refresh_key_replayed_after_admission_queues_nothing() {
    let h = setup(
        "skill_receipt_refresh",
        crate::models::assistant_settings::AccessMode::Autopilot,
    )
    .await;
    let row = live_thread(&h).await;
    let agent_id = row.agent_id.clone().unwrap();
    attach_skill(&h, &agent_id).await;
    let card = proposed(&h, &row.id).await;
    settle(&h, &row.id).await;
    set_pins(&h, &agent_id, Vec::new()).await;
    let pressed = new_key();
    let shown = card_now(&h, &row.id, &card).await.revision;
    assert_eq!(
        refresh_with(&h, &row.id, &card, &pressed, shown).await["outcome"],
        "queued"
    );
    idle(&h, &row.id).await;
    let admitted = card_now(&h, &row.id, &card).await;
    assert!(!admitted.refresh_pending, "the refresh was admitted");
    let ran = turns(&h).await;
    // The same key after admission: the original answer, nothing else.
    assert_eq!(
        refresh_with(&h, &row.id, &card, &pressed, shown).await["outcome"],
        "queued"
    );
    nothing_happened(&h, &row.id, &card, &admitted, ran).await;
    // A Start with that key is a different action.
    assert!(matches!(
        press(
            &h,
            test_auth_user(OWNER),
            &row.id,
            &card,
            keyed(&pressed, admitted.revision)
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    // A new key at the current revision is a new press.
    assert_eq!(
        refresh_with(&h, &row.id, &card, &new_key(), admitted.revision).await["outcome"],
        "queued"
    );
    idle(&h, &row.id).await;
    assert_eq!(turns(&h).await, ran + 1);
    h.finish().await;
}

#[tokio::test]
async fn a_start_key_replayed_after_stop_queues_nothing() {
    let h = setup(
        "skill_receipt_start_stop",
        crate::models::assistant_settings::AccessMode::Autopilot,
    )
    .await;
    let row = live_thread(&h).await;
    attach_skill(&h, row.agent_id.as_deref().unwrap()).await;
    let card = proposed(&h, &row.id).await;
    // Pressed while NyxBot is working: the start waits for that turn.
    let pressed = new_key();
    let shown = card_now(&h, &row.id, &card).await.revision;
    let answer = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        keyed(&pressed, shown),
    )
    .await
    .unwrap();
    assert_eq!(answer["outcome"], "queued");
    // The owner stops the chat: the queued start is dropped and the card is
    // open again.
    Box::pin(crate::handlers::assistant_nyxagent::stop(
        State(h.state.clone()),
        test_auth_user(OWNER),
        Path(row.id.clone()),
    ))
    .await
    .unwrap();
    let live = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    engine::finish_turn(
        &h.state.db,
        &live,
        &live.credential_api_key_id,
        &new_key(),
        &engine::TurnResult {
            text: String::new(),
            session_id: None,
            response_id: None,
            error: Some(engine::TurnError::internal("cancelled", "stop")),
        },
    )
    .await
    .unwrap();
    let reopened = card_now(&h, &row.id, &card).await;
    assert_eq!(reopened.status, CardStatus::Open);
    assert_eq!(reopened.outcome, Some(CardOutcome::Stopped));
    let ran = turns(&h).await;
    let replayed = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        keyed(&pressed, shown),
    )
    .await
    .unwrap();
    assert_eq!(replayed["outcome"], "queued", "the original answer");
    nothing_happened(&h, &row.id, &card, &reopened, ran).await;
    assert_eq!(count(&h, RUNS).await, 0);
    // A new key at the current revision starts it.
    let started = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        keyed(&new_key(), reopened.revision),
    )
    .await
    .unwrap();
    assert_eq!(started["outcome"], "queued");
    idle(&h, &row.id).await;
    assert_eq!(count(&h, RUNS).await, 1);
    h.finish().await;
}

#[tokio::test]
async fn an_add_and_start_key_replayed_after_an_attach_failure_queues_nothing() {
    let h = setup(
        "skill_receipt_attach",
        crate::models::assistant_settings::AccessMode::Autopilot,
    )
    .await;
    let row = live_thread(&h).await;
    let card = proposed(&h, &row.id).await;
    settle(&h, &row.id).await;
    let pressed = new_key();
    let shown = card_now(&h, &row.id, &card).await.revision;
    let answer = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        keyed(&pressed, shown),
    )
    .await
    .unwrap();
    assert_eq!(answer["outcome"], "attaching");
    // The agent never attaches it: the card is open again.
    idle(&h, &row.id).await;
    let failed = card_now(&h, &row.id, &card).await;
    assert_eq!(
        (failed.status, failed.outcome),
        (CardStatus::Open, Some(CardOutcome::AttachNotStarted))
    );
    let ran = turns(&h).await;
    let replayed = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        keyed(&pressed, shown),
    )
    .await
    .unwrap();
    assert_eq!(replayed["outcome"], "attaching", "the original answer");
    nothing_happened(&h, &row.id, &card, &failed, ran).await;
    // A new key at the current revision is a new Add & start.
    let again = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        keyed(&new_key(), failed.revision),
    )
    .await
    .unwrap();
    assert_eq!(again["outcome"], "attaching");
    idle(&h, &row.id).await;
    assert_eq!(turns(&h).await, ran + 1);
    h.finish().await;
}

#[tokio::test]
async fn a_resume_key_replayed_after_later_presses_queues_nothing() {
    let h = setup(
        "skill_receipt_resume",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = stopped_run(&h).await;
    let resume = ResumeKind::Resume;
    let first = new_key();
    let shown = run_of(&h, &row.id, &run).await.revision;
    assert_eq!(
        run_action(&h, &row.id, &run, resume, &first, shown)
            .await
            .unwrap()["outcome"],
        "queued"
    );
    idle(&h, &row.id).await;
    let paused = run_of(&h, &row.id, &run).await;
    assert_eq!(paused.state, RunState::Paused);
    assert_eq!(
        run_action(&h, &row.id, &run, resume, &new_key(), paused.revision)
            .await
            .unwrap()["outcome"],
        "queued"
    );
    idle(&h, &row.id).await;
    let paused = run_of(&h, &row.id, &run).await;
    assert_eq!(paused.state, RunState::Paused);
    assert_eq!(paused.attempts, 3);
    let ran = turns(&h).await;
    // The first key, after admission and a later press with another key.
    assert_eq!(
        run_action(&h, &row.id, &run, resume, &first, shown)
            .await
            .unwrap()["outcome"],
        "queued"
    );
    let after = run_of(&h, &row.id, &run).await;
    assert_eq!(after.revision, paused.revision, "the run did not move");
    assert!(after.resume_pending.is_none());
    assert_eq!(owner_actions_queued(&h, &row.id).await, 0);
    assert_eq!(turns(&h).await, ran);
    // Retry with a Resume key is a different action.
    assert!(matches!(
        run_action(&h, &row.id, &run, ResumeKind::Retry, &first, shown).await,
        Err(AppError::Conflict(_))
    ));
    // A new key at the current revision resumes it again.
    assert_eq!(
        run_action(&h, &row.id, &run, resume, &new_key(), after.revision)
            .await
            .unwrap()["outcome"],
        "queued"
    );
    idle(&h, &row.id).await;
    assert_eq!(run_of(&h, &row.id, &run).await.attempts, 4);
    h.finish().await;
}

/// Receipts are bounded: after nine later accepted actions the first key's
/// receipt is gone. Replayed with the revision it was pressed at, that key is
/// an unknown key at an old revision: `changed`, nothing moved or queued. A
/// press at the current revision still works.
#[tokio::test]
async fn a_key_replayed_after_nine_later_accepted_actions_does_nothing() {
    let h = setup(
        "skill_receipt_evicted",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = stopped_run(&h).await;
    let resume = ResumeKind::Resume;
    let first = new_key();
    let shown = run_of(&h, &row.id, &run).await.revision;
    assert_eq!(
        run_action(&h, &row.id, &run, resume, &first, shown)
            .await
            .unwrap()["outcome"],
        "queued"
    );
    idle(&h, &row.id).await;
    for later in 0..9 {
        let current = run_of(&h, &row.id, &run).await;
        assert_eq!(current.state, RunState::Paused, "press {later}");
        assert_eq!(
            run_action(&h, &row.id, &run, resume, &new_key(), current.revision)
                .await
                .unwrap()["outcome"],
            "queued",
            "press {later}"
        );
        idle(&h, &row.id).await;
    }
    let before = run_of(&h, &row.id, &run).await;
    // One start, the first Resume and nine later ones.
    assert_eq!(before.attempts, 11);
    assert_eq!(before.receipts.len(), MAX_RECEIPTS);
    assert!(
        receipt(&before.receipts, &first).is_none(),
        "the first key's receipt was evicted"
    );
    let ran = turns(&h).await;
    let replayed = run_action(&h, &row.id, &run, resume, &first, shown)
        .await
        .unwrap();
    assert_eq!(replayed["outcome"], "changed");
    assert_eq!(replayed["run"]["revision"], before.revision);
    let after = run_of(&h, &row.id, &run).await;
    assert_eq!(after.revision, before.revision, "the run did not move");
    assert!(after.resume_pending.is_none());
    assert_eq!(after.attempts, before.attempts);
    assert_eq!(owner_actions_queued(&h, &row.id).await, 0, "nothing queued");
    assert_eq!(turns(&h).await, ran, "no turn ran");
    // A current press still works.
    assert_eq!(
        run_action(&h, &row.id, &run, resume, &new_key(), after.revision)
            .await
            .unwrap()["outcome"],
        "queued"
    );
    idle(&h, &row.id).await;
    assert_eq!(run_of(&h, &row.id, &run).await.attempts, 12);
    h.finish().await;
}

/// A new key at a revision the record has moved past answers `changed` for
/// every keyed action (Start, Refresh, Resume, Retry): 200, the current
/// record, nothing moved, nothing queued, no turn.
#[tokio::test]
async fn a_new_key_at_a_stale_revision_answers_changed() {
    let h = setup(
        "skill_receipt_changed",
        crate::models::assistant_settings::AccessMode::Autopilot,
    )
    .await;
    let row = live_thread(&h).await;
    let agent_id = row.agent_id.clone().unwrap();
    attach_skill(&h, &agent_id).await;
    let card = proposed(&h, &row.id).await;
    settle(&h, &row.id).await;
    let current = card_now(&h, &row.id, &card).await;
    let stale = current.revision - 1;
    let ran = turns(&h).await;
    let start = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        keyed(&new_key(), stale),
    )
    .await
    .unwrap();
    assert_eq!(start["outcome"], "changed");
    assert_eq!(start["card"]["revision"], current.revision);
    nothing_happened(&h, &row.id, &card, &current, ran).await;
    assert_eq!(
        refresh_with(&h, &row.id, &card, &new_key(), stale).await["outcome"],
        "changed"
    );
    nothing_happened(&h, &row.id, &card, &current, ran).await;
    assert_eq!(count(&h, RUNS).await, 0);
    // At the current revision the same press acts.
    let started = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        keyed(&new_key(), current.revision),
    )
    .await
    .unwrap();
    assert_eq!(started["outcome"], "queued");
    h.finish().await;

    // Resume and Retry of a run.
    let h = setup(
        "skill_receipt_changed_run",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = stopped_run(&h).await;
    let current = run_of(&h, &row.id, &run).await;
    let ran = turns(&h).await;
    for kind in [ResumeKind::Resume, ResumeKind::Retry] {
        let answer = run_action(&h, &row.id, &run, kind, &new_key(), current.revision - 1)
            .await
            .unwrap();
        assert_eq!(answer["outcome"], "changed");
        assert_eq!(answer["run"]["revision"], current.revision);
        let after = run_of(&h, &row.id, &run).await;
        assert_eq!(after.revision, current.revision, "the run did not move");
        assert!(after.resume_pending.is_none());
        assert_eq!(owner_actions_queued(&h, &row.id).await, 0);
        assert_eq!(turns(&h).await, ran);
    }
    assert_eq!(
        run_action(
            &h,
            &row.id,
            &run,
            ResumeKind::Resume,
            &new_key(),
            current.revision
        )
        .await
        .unwrap()["outcome"],
        "queued"
    );
    h.finish().await;
}
