//! Owner-action idempotency (#2331): the card or run that accepted an
//! action keeps its key, kind and original outcome, so the same key answers
//! that outcome whatever happened since (admission, Stop, an attach failure,
//! later presses) and never moves the record or queues another event. A new
//! key is a new press.

use super::*;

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

/// A replay answers at once: nothing moved, nothing queued, no turn.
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

async fn refresh_with(h: &Harness, id: &str, card: &str, key: &str) -> Value {
    let Json(answer) = refresh(
        State(h.state.clone()),
        test_auth_user(OWNER),
        Path((id.to_owned(), card.to_owned())),
        fixed_key(key),
    )
    .await
    .unwrap();
    serde_json::to_value(answer).unwrap()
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
    let pressed = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        refresh_with(&h, &row.id, &card, &pressed).await["outcome"],
        "queued"
    );
    idle(&h, &row.id).await;
    let admitted = card_now(&h, &row.id, &card).await;
    assert!(!admitted.refresh_pending, "the refresh was admitted");
    let seen = turns(&h).await;
    // The same key after admission: the original answer, nothing else.
    assert_eq!(
        refresh_with(&h, &row.id, &card, &pressed).await["outcome"],
        "queued"
    );
    nothing_happened(&h, &row.id, &card, &admitted, seen).await;
    // A Start with that key is a different action.
    assert!(matches!(
        press(
            &h,
            test_auth_user(OWNER),
            &row.id,
            &card,
            fixed_key(&pressed)
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    // A new key is a new press.
    let again = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        refresh_with(&h, &row.id, &card, &again).await["outcome"],
        "queued"
    );
    idle(&h, &row.id).await;
    assert_eq!(turns(&h).await, seen + 1);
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
    let pressed = uuid::Uuid::new_v4().to_string();
    let answer = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        fixed_key(&pressed),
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
        &uuid::Uuid::new_v4().to_string(),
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
    let seen = turns(&h).await;
    let replayed = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        fixed_key(&pressed),
    )
    .await
    .unwrap();
    assert_eq!(replayed["outcome"], "queued", "the original answer");
    nothing_happened(&h, &row.id, &card, &reopened, seen).await;
    assert_eq!(count(&h, RUNS).await, 0);
    // A new key starts it.
    let started = press(&h, test_auth_user(OWNER), &row.id, &card, key())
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
    let pressed = uuid::Uuid::new_v4().to_string();
    let answer = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        fixed_key(&pressed),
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
    let seen = turns(&h).await;
    let replayed = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        fixed_key(&pressed),
    )
    .await
    .unwrap();
    assert_eq!(replayed["outcome"], "attaching", "the original answer");
    nothing_happened(&h, &row.id, &card, &failed, seen).await;
    // A new key is a new Add & start.
    let again = press(&h, test_auth_user(OWNER), &row.id, &card, key())
        .await
        .unwrap();
    assert_eq!(again["outcome"], "attaching");
    idle(&h, &row.id).await;
    assert_eq!(turns(&h).await, seen + 1);
    h.finish().await;
}

#[tokio::test]
async fn a_resume_key_replayed_after_later_presses_queues_nothing() {
    let h = setup(
        "skill_receipt_resume",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    let path = || Path((row.id.clone(), run.clone()));
    let Json(stopped) = stop_run(State(h.state.clone()), test_auth_user(OWNER), path())
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(stopped).unwrap()["outcome"], "stopped");
    settle(&h, &row.id).await;
    let resume = |key: String| {
        let state = h.state.clone();
        let path = path();
        async move {
            resume_run(State(state), test_auth_user(OWNER), path, fixed_key(&key))
                .await
                .map(|Json(answer)| serde_json::to_value(answer).unwrap())
        }
    };
    let first = uuid::Uuid::new_v4().to_string();
    assert_eq!(resume(first.clone()).await.unwrap()["outcome"], "queued");
    idle(&h, &row.id).await;
    assert_eq!(run_of(&h, &row.id, &run).await.state, RunState::Paused);
    let second = uuid::Uuid::new_v4().to_string();
    assert_eq!(resume(second.clone()).await.unwrap()["outcome"], "queued");
    idle(&h, &row.id).await;
    let paused = run_of(&h, &row.id, &run).await;
    assert_eq!(paused.state, RunState::Paused);
    assert_eq!(paused.attempts, 3);
    let seen = turns(&h).await;
    // The first key, after admission and a later press with another key.
    assert_eq!(resume(first.clone()).await.unwrap()["outcome"], "queued");
    let after = run_of(&h, &row.id, &run).await;
    assert_eq!(after.revision, paused.revision, "the run did not move");
    assert!(after.resume_pending.is_none());
    assert_eq!(owner_actions_queued(&h, &row.id).await, 0);
    assert_eq!(turns(&h).await, seen);
    // Retry with a Resume key is a different action.
    assert!(matches!(
        retry_run(
            State(h.state.clone()),
            test_auth_user(OWNER),
            path(),
            fixed_key(&first)
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    // A new key resumes it again.
    assert_eq!(
        resume(uuid::Uuid::new_v4().to_string()).await.unwrap()["outcome"],
        "queued"
    );
    idle(&h, &row.id).await;
    assert_eq!(run_of(&h, &row.id, &run).await.attempts, 4);
    h.finish().await;
}
