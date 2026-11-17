//! Invisible run writes must fence stale replacements without changing the visible revision.
use super::*;
use crate::services::durable_wake_tests::resume_after;

async fn waiting(h: &Harness, enrolled: bool) -> (AssistantConversation, String, String) {
    let (row, run) = bound_run_enrollment(h, enrolled).await;
    let link = super::stop::new_link(h).await;
    super::stop::watched(h, &row, &link).await;
    skill_runs::waits::connect_link(&h.state.db, &chat(h, &row.id).await, &link)
        .await
        .unwrap();
    (row, run, link)
}

fn later() -> chrono::DateTime<chrono::Utc> {
    chrono::Utc::now() + chrono::Duration::minutes(2)
}

pub(super) async fn owner_turn(h: &Harness, id: &str, enrolled: bool) -> AssistantConversation {
    let mut start = engine::TurnStart::from(&engine::TurnRequest {
        conversation_id: Some(id.into()),
        text: "continue researching".into(),
        agent_id: None,
        model: None,
        access_mode: None,
        attachment_ids: vec![],
        acknowledgement_id: None,
        retry_of: None,
    });
    start.owner_instruction_source = Some(engine::OwnerInstructionSource::FirstPartyOwner);
    start.execution_enrollment = enrolled;
    engine::begin_turn(&h.state.db, OWNER, start, &h.state.encryption_keys)
        .await
        .unwrap()
}

#[tokio::test]
async fn stale_wait_sweep_preserves_new_binding_and_stop_revokes_its_task() {
    use crate::services::execution_permission_dispatch::{phase_b_tests, tasks};
    let h = setup(
        "skill_runs_version_bind",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    phase_b_tests::enroll(&h.state.db, OWNER).await;
    let (row, run, link) = waiting(&h, true).await;
    settle(&h, &row.id).await;
    let before = run_of(&h, &row.id, &run).await;
    assert!(before.turn_id.is_none());
    resume_after(
        "skill_run_wait_read",
        skill_runs::lifecycle::run_waits_at(&h.state.db, 10, later()),
        async {
            owner_turn(&h, &row.id, true).await;
            let bound = run_of(&h, &row.id, &run).await;
            assert_eq!(bound.revision, before.revision);
            assert!(bound.version > before.version);
            super::stop::completed(&h, &link).await;
        },
    )
    .await;
    let authority = chat(&h, &row.id).await;
    let task = authority.execution_task.as_ref().unwrap();
    let bound = run_of(&h, &row.id, &run).await;
    assert_eq!(bound.turn_id, authority.turn_id);
    assert_eq!(bound.turn_ids.last(), authority.turn_id.as_ref());
    let stopped = skill_runs::runs::stop(&h.state.db, OWNER, &row.id, &run)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stopped.turn_id, authority.turn_id);
    let active = engine::get(&h.state.db, OWNER, &row.id)
        .await
        .unwrap()
        .active_turn
        .unwrap();
    assert!(active.stop_requested);
    let root = h
        .state
        .db
        .collection::<bson::Document>(tasks::collection(&task.task))
        .find_one(doc! {"_id": &task.task.root_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        root.get_document("execution_task")
            .unwrap()
            .get_bool("cancelled"),
        Ok(true)
    );
    assert_eq!(
        root.get_document("execution_task")
            .unwrap()
            .get_i64("epoch"),
        Ok(task.epoch + 1)
    );
    h.finish().await;
}

#[tokio::test]
async fn stale_wait_sweep_cannot_restore_an_invisible_unbind_and_retries_next_tick() {
    let h = setup(
        "skill_runs_version_unbind",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run, link) = waiting(&h, false).await;
    let before = run_of(&h, &row.id, &run).await;
    resume_after(
        "skill_run_wait_read",
        skill_runs::lifecycle::run_waits_at(&h.state.db, 10, later()),
        async {
            settle(&h, &row.id).await;
            let unbound = run_of(&h, &row.id, &run).await;
            assert_eq!(unbound.revision, before.revision);
            assert!(unbound.turn_id.is_none());
            super::stop::completed(&h, &link).await;
        },
    )
    .await;
    let unbound = run_of(&h, &row.id, &run).await;
    assert!(unbound.turn_id.is_none());
    assert_eq!(unbound.revision, before.revision);
    skill_runs::lifecycle::run_waits_at(&h.state.db, 10, later())
        .await
        .unwrap();
    let retried = run_of(&h, &row.id, &run).await;
    assert!(retried.turn_id.is_none());
    assert!(retried.revision > before.revision);
    h.finish().await;
}

#[tokio::test]
async fn held_detail_survives_a_stale_sweep_replacement() {
    let h = setup(
        "skill_runs_version_detail",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run, link) = waiting(&h, false).await;
    let authority = chat(&h, &row.id).await;
    tool(
        &h.state,
        &authority,
        "skill_step",
        &step_args(&run, "step-1", "waiting", Some("First")),
    )
    .await
    .unwrap();
    resume_after(
        "skill_run_wait_read",
        skill_runs::lifecycle::run_waits_at(&h.state.db, 10, later()),
        async {
            let (_, refused) = tool(
                &h.state,
                &authority,
                "skill_step",
                &step_args(&run, "step-1", "waiting", Some("Held")),
            )
            .await
            .unwrap();
            assert!(!refused);
            assert_eq!(
                run_of(&h, &row.id, &run).await.pending_detail.unwrap().text,
                "Held"
            );
            super::stop::completed(&h, &link).await;
        },
    )
    .await;
    assert_eq!(
        run_of(&h, &row.id, &run).await.pending_detail.unwrap().text,
        "Held"
    );
    skill_runs::lifecycle::run_waits_at(&h.state.db, 10, later())
        .await
        .unwrap();
    assert!(
        skill_runs::steps::flush(&h.state.db, OWNER, &run)
            .await
            .unwrap()
    );
    assert_eq!(
        run_of(&h, &row.id, &run).await.steps[0].detail.as_deref(),
        Some("Held")
    );
    h.finish().await;
}

#[tokio::test]
async fn step_update_retries_an_invisible_wait_check_move() {
    let h = setup(
        "skill_runs_version_wait_check",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run, _) = waiting(&h, false).await;
    let authority = chat(&h, &row.id).await;
    let before = run_of(&h, &row.id, &run).await;
    let args = step_args(&run, "step-1", "waiting", Some("Still researching"));
    let request = skill_runs::steps::parse_request(&args).unwrap();
    let result = std::sync::Mutex::new(None);
    resume_after(
        "skill_run_step_read",
        async {
            let applied = skill_runs::steps::agent_update(&h.state.db, &authority, &request)
                .await
                .unwrap()
                .unwrap();
            *result.lock().unwrap() = Some(applied);
        },
        async {
            skill_runs::lifecycle::run_waits_at(&h.state.db, 10, later())
                .await
                .unwrap();
            let moved = run_of(&h, &row.id, &run).await;
            assert_eq!(moved.revision, before.revision);
            assert!(moved.version > before.version);
            assert_ne!(moved.wait_check_at, before.wait_check_at);
        },
    )
    .await;
    assert_eq!(
        result.into_inner().unwrap().unwrap().run.steps[0]
            .detail
            .as_deref(),
        Some("Still researching")
    );
    h.finish().await;
}

#[tokio::test]
async fn keyed_resume_retries_an_invisible_progress_write_without_changed() {
    let h = setup(
        "skill_runs_version_resume",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    let turn = chat(&h, &row.id).await.turn_id.unwrap();
    settle(&h, &row.id).await;
    let before = run_of(&h, &row.id, &run).await;
    let key = run_key(&h, &row.id, &run).await;
    resume_after(
        "skill_run_resume_read",
        async {
            let Json(answer) = resume_run(
                State(h.state.clone()),
                test_auth_user(OWNER),
                Path((row.id.clone(), run.clone())),
                key,
            )
            .await
            .unwrap();
            assert_eq!(serde_json::to_value(answer).unwrap()["outcome"], "queued");
        },
        async {
            assert!(
                skill_runs::steps::claim_progress(&h.state.db, &before, 0, &turn)
                    .await
                    .unwrap()
            );
            assert_eq!(run_of(&h, &row.id, &run).await.revision, before.revision);
        },
    )
    .await;
    idle(&h, &row.id).await;
    h.finish().await;
}
