//! A run's terminal write and its thread-marker clear commit together
//! (#2331). Retry and Resume reuse the run's ID and set the marker again, so
//! a separate, later clear could erase the next attempt's marker and leave
//! its step running unattended. Each test pauses a terminal transition
//! between its run write and its marker clear and shows that no Retry can
//! act there; once it commits, Retry and admission bind the next attempt and
//! a normal turn end settles the run as usual.

use super::*;
use crate::services::durable_wake_tests::resume_after;

/// Retry while the terminal write is still uncommitted: every other reader
/// still sees the run running, so the press is refused and changes nothing.
async fn retry_cannot_interleave(h: &Harness, row: &AssistantConversation, run: &str) {
    let refused = retry_run(
        State(h.state.clone()),
        test_auth_user(OWNER),
        Path((row.id.clone(), run.to_owned())),
        run_key(h, &row.id, run).await,
    )
    .await;
    assert!(
        matches!(refused, Err(AppError::Conflict(_))),
        "no interleaved Retry"
    );
}

/// Retry once the failure committed, then the next turn (the real wake and
/// NyxAgent stand-in) carries it out and ends normally: the marker names the
/// run throughout and its running step pauses, nothing is left running.
async fn retried_turn_settles_the_run(h: &Harness, row: &AssistantConversation, run: &str) {
    let failed = run_of(h, &row.id, run).await;
    assert_eq!(failed.state, RunState::Failed);
    let thread = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    assert!(
        thread.open_skill_run_id.is_none(),
        "cleared with the failure"
    );
    let Json(retried) = retry_run(
        State(h.state.clone()),
        test_auth_user(OWNER),
        Path((row.id.clone(), run.to_owned())),
        run_key(h, &row.id, run).await,
    )
    .await
    .unwrap();
    assert_eq!(serde_json::to_value(retried).unwrap()["outcome"], "queued");
    let marked = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    assert_eq!(marked.open_skill_run_id.as_deref(), Some(run));
    if marked.active_turn.is_some() {
        settle(h, &row.id).await;
        Box::pin(crate::handlers::assistant_team::wake(
            &h.state, OWNER, &row.id,
        ))
        .await;
    }
    let ended = idle(h, &row.id).await;
    assert_eq!(ended.open_skill_run_id.as_deref(), Some(run));
    let after = run_of(h, &row.id, run).await;
    assert_eq!(after.state, RunState::Paused, "{after:?}");
    assert!(after.attempts >= 2);
    assert!(
        after
            .steps
            .iter()
            .all(|step| step.state != StepState::Running),
        "nothing left running"
    );
    assert!(
        after
            .steps
            .iter()
            .filter_map(|step| step.outcome.as_ref())
            .all(|outcome| outcome.code != "turn_lost"),
        "the retried turn was settled, not lost"
    );
}

/// The agent fails the step (`nyxid__skill_step`): the run fails.
#[tokio::test]
async fn a_failed_step_and_its_marker_clear_commit_together() {
    let h = setup(
        "skill_run_marker_step",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    let chat = chat(&h, &row.id).await;
    resume_after(
        "skill_run_ended_stored",
        tool(
            &h.state,
            &chat,
            "skill_step",
            &step_args(&run, "step-1", "failed", None),
        ),
        retry_cannot_interleave(&h, &row, &run),
    )
    .await;
    retried_turn_settles_the_run(&h, &row, &run).await;
    h.finish().await;
}

/// The wait sweep sees the step's connect link expired: the run fails.
#[tokio::test]
async fn a_wait_expiry_and_its_marker_clear_commit_together() {
    let h = setup(
        "skill_run_marker_wait",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    let link = super::stop::new_link(&h).await;
    skill_runs::waits::connect_link(&h.state.db, &chat(&h, &row.id).await, &link)
        .await
        .unwrap();
    settle(&h, &row.id).await;
    assert_eq!(run_of(&h, &row.id, &run).await.state, RunState::Waiting);
    h.state
        .db
        .collection::<bson::Document>(crate::models::connect_link::COLLECTION_NAME)
        .update_one(doc! {"_id": &link}, doc! {"$set": {"status": "expired"}})
        .await
        .unwrap();
    h.state
        .db
        .collection::<bson::Document>(RUNS)
        .update_one(
            doc! {"_id": &run},
            doc! {"$set": {"wait_check_at": bson::DateTime::now()}},
        )
        .await
        .unwrap();
    resume_after(
        "skill_run_ended_stored",
        skill_runs::lifecycle::sweep_batch(&h.state.db, 10),
        retry_cannot_interleave(&h, &row, &run),
    )
    .await;
    retried_turn_settles_the_run(&h, &row, &run).await;
    h.finish().await;
}

/// The run's turn vanished without the settlement hook (an old binary):
/// the marker walk ends that turn as lost and the run fails.
#[tokio::test]
async fn a_lost_turn_and_its_marker_clear_commit_together() {
    let h = setup(
        "skill_run_marker_lost",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    h.state
        .db
        .collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &row.id},
            doc! {"$set": {"active_turn": bson::Bson::Null}},
        )
        .await
        .unwrap();
    resume_after(
        "skill_run_ended_stored",
        skill_runs::lifecycle::sweep_batch(&h.state.db, 10),
        retry_cannot_interleave(&h, &row, &run),
    )
    .await;
    retried_turn_settles_the_run(&h, &row, &run).await;
    h.finish().await;
}

/// Retry admits its event turn before spawning the runner. Hold that admission
/// until settle has read the turn, then let the real runner win the window.
#[tokio::test]
async fn settle_waits_for_the_real_retry_runner_after_its_read() {
    let h = setup(
        "skill_run_marker_runner_race",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    let (_, refused) = tool(
        &h.state,
        &chat(&h, &row.id).await,
        "skill_step",
        &step_args(&run, "step-1", "failed", None),
    )
    .await
    .unwrap();
    assert!(!refused);
    settle(&h, &row.id).await;
    let pause = crate::test_utils::install_admission_pause(&h.state.db);
    let mut retry = Box::pin(retry_run(
        State(h.state.clone()),
        test_auth_user(OWNER),
        Path((row.id.clone(), run.clone())),
        run_key(&h, &row.id, &run).await,
    ));
    tokio::time::timeout(Duration::from_secs(30), async {
        tokio::select! {
            _ = &mut retry => panic!("Retry must pause before spawning its runner"),
            () = pause.entered.notified() => {},
        }
    })
    .await
    .expect("Retry admitted its event turn");
    let admitted = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    let turn = admitted.active_turn.as_ref().unwrap();
    assert_eq!(
        turn.origin,
        crate::models::assistant_conversation::TurnOrigin::Event
    );
    assert!(!turn.stop_requested);
    assert!(turn.restart_admission.is_none());
    resume_after("skill_test_settle_read", settle(&h, &row.id), async {
        pause.resume.notify_one();
        let Json(response) = retry.await.unwrap();
        assert_eq!(serde_json::to_value(response).unwrap()["outcome"], "queued");
        idle(&h, &row.id).await;
    })
    .await;
    let reply = engine::messages(&h.state.db, OWNER, &row.id, 10, None)
        .await
        .unwrap()
        .into_iter()
        .find(|message| message.turn_id == turn.turn_id && message.role == "assistant")
        .unwrap();
    assert_eq!(
        reply.text, "Work finished",
        "the real runner wrote the reply"
    );
    assert_eq!(reply.status, "completed");
    assert!(reply.error_code.is_none());
    assert_eq!(run_of(&h, &row.id, &run).await.state, RunState::Paused);
    h.finish().await;
}

#[tokio::test]
async fn marker_repair_cannot_restore_a_run_that_expires_after_its_read() {
    let h = setup(
        "skill_run_marker_expiry_race",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    let link = super::stop::new_link(&h).await;
    super::stop::watched(&h, &row, &link).await;
    skill_runs::waits::connect_link(&h.state.db, &chat(&h, &row.id).await, &link)
        .await
        .unwrap();
    settle(&h, &row.id).await;
    h.state
        .db
        .collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&row.id},
            doc! {"$unset":{"open_skill_run_id":""}},
        )
        .await
        .unwrap();
    resume_after(
        "skill_run_marker_read",
        skill_runs::lifecycle::restore_run_marker(&h.state.db, OWNER, &row.id, &run),
        async {
            h.state
                .db
                .collection::<bson::Document>(crate::models::connect_link::COLLECTION_NAME)
                .update_one(doc! {"_id":&link}, doc! {"$set":{"status":"expired"}})
                .await
                .unwrap();
            h.state
                .db
                .collection::<bson::Document>(RUNS)
                .update_one(
                    doc! {"_id":&run},
                    doc! {"$set":{"wait_check_at":bson::DateTime::now()}},
                )
                .await
                .unwrap();
            skill_runs::lifecycle::sweep_batch(&h.state.db, 10)
                .await
                .unwrap();
            assert_eq!(run_of(&h, &row.id, &run).await.state, RunState::Failed);
        },
    )
    .await;
    assert!(
        engine::get(&h.state.db, OWNER, &row.id)
            .await
            .unwrap()
            .open_skill_run_id
            .is_none()
    );
    h.finish().await;
}
