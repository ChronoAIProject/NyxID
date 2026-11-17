//! A skill run's Stop and its bound turn (#2331): the exact turn is asked to
//! stop in the transaction that cancels the run, and the rest of that turn's
//! cancellation is keyed to it, durable and retryable.

use super::*;
use crate::{
    models::{
        assistant_conversation::{REPORT_PROVENANCE_V1, TurnOrigin},
        async_service_operation::{
            AsyncOperationContract, AsyncServiceOperation, COLLECTION_NAME as WATCHES,
            DeliveryBinding,
        },
        machine_job::COLLECTION_NAME as JOBS,
    },
    services::durable_wake_tests::{drop_after, resume_after},
};

const NODE: &str = "7a4c1d3e-1111-4222-8333-944455556666";

/// An async watch `turn` submitted that is still waiting on the service. It
/// has no operation ID yet, so cancelling it never calls the service.
async fn watch(h: &Harness, row: &AssistantConversation, turn: &str) -> String {
    let now = Utc::now();
    let id = uuid::Uuid::new_v4().to_string();
    h.state
        .db
        .collection::<AsyncServiceOperation>(WATCHES)
        .insert_one(AsyncServiceOperation {
            artifact_catalog_service_id: None,
            artifact_mode: None,
            artifact_result: None,
            artifact_event_turn_id: None,
            execution_task: None,
            instruction_receipt_version: 0,
            shared_execution: None,
            secret_context_versions: Default::default(),
            cma: None,
            id: id.clone(),
            user_id: OWNER.into(),
            conversation_id: row.id.clone(),
            agent_id: row.agent_id.clone().unwrap(),
            turn_id: turn.into(),
            api_key_id: row.credential_api_key_id.clone(),
            service_id: "test-service".into(),
            submit_endpoint_id: "submit".into(),
            contract: AsyncOperationContract {
                presentation: None,
                status_operation: "status".into(),
                result_operation: "result".into(),
                cancel_operation: None,
                id_field: "id".into(),
                id_parameter: "id".into(),
                status_field: "status".into(),
                success_states: vec!["done".into()],
                failure_states: vec!["failed".into()],
                error_field: None,
            },
            delivery: DeliveryBinding {
                automation_work: None,
                invocation_id: None,
                platform_reply: None,
                platform_origin: None,
                origin: TurnOrigin::User,
                channel: None,
                reply_channel: None,
                group_id: None,
                group_request_id: None,
                voice_request_id: None,
                trigger_run_id: None,
                report_to: None,
                report_provenance: REPORT_PROVENANCE_V1,
            },
            operation_id: None,
            execution_binding: None,
            authority_version: 0,
            contract_binding: None,
            state: "waiting".into(),
            reason: None,
            attempts: 0,
            lease_id: None,
            lease_until: None,
            created_at: now,
            deadline: now + chrono::Duration::hours(1),
            poll_at: now + chrono::Duration::hours(1),
            expires_at: now + chrono::Duration::hours(1),
            result_encrypted: None,
        })
        .await
        .unwrap();
    id
}

/// A machine job `turn` issued that is still running.
async fn job(h: &Harness, row: &AssistantConversation, turn: &str) -> String {
    let id = uuid::Uuid::new_v4().to_string();
    let now = bson::DateTime::now();
    h.state
        .db
        .collection::<bson::Document>(JOBS)
        .insert_one(doc! {"_id": &id, "user_id": OWNER, "node_id": NODE,
        "conversation_id": &row.id, "issuing_turn_id": turn, "state": "running",
        "created_at": now, "expires_at": bson::DateTime::from_chrono(Utc::now() + chrono::Duration::hours(1))})
        .await
        .unwrap();
    id
}

async fn state_of(h: &Harness, collection: &str, id: &str) -> String {
    h.state
        .db
        .collection::<bson::Document>(collection)
        .find_one(doc! {"_id": id})
        .await
        .unwrap()
        .unwrap()
        .get_str("state")
        .unwrap()
        .to_owned()
}

async fn press_stop(h: &Harness, row: &AssistantConversation, run: &str) -> Value {
    let Json(answer) = Box::pin(stop_run(
        State(h.state.clone()),
        test_auth_user(OWNER),
        Path((row.id.clone(), run.to_owned())),
    ))
    .await
    .unwrap();
    serde_json::to_value(answer).unwrap()
}

/// Bind the run's turn to a machine node, as a machine tool call does.
async fn used_node(h: &Harness, row: &AssistantConversation) {
    h.state
        .db
        .collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &row.id},
            doc! {"$addToSet": {"active_turn.machine_node_ids": NODE}},
        )
        .await
        .unwrap();
}

fn turn_of(row: &AssistantConversation) -> String {
    row.active_turn.as_ref().unwrap().turn_id.clone()
}

/// The process stops right after the Stop transaction commits. The run is
/// cancelled and its exact turn already carries the stop request (they
/// committed together); the turn's transports wait. A repeated Stop on the
/// ended run completes that cancellation, and a third answers already_ended.
#[tokio::test]
async fn a_stop_that_dies_after_its_commit_is_completed_by_pressing_stop_again() {
    let h = setup(
        "skill_run_stop_crash",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    used_node(&h, &row).await;
    let live = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    let turn = turn_of(&live);
    let watch_id = watch(&h, &live, &turn).await;
    let job_id = job(&h, &live, &turn).await;
    drop_after(
        "skill_run_stop_committed",
        stop_run(
            State(h.state.clone()),
            test_auth_user(OWNER),
            Path((row.id.clone(), run.clone())),
        ),
    )
    .await;
    let ended = run_of(&h, &row.id, &run).await;
    assert_eq!(ended.state, RunState::Cancelled);
    assert!(!ended.open);
    let outstanding = ended.turn_stop.clone().expect("the turn stop is recorded");
    assert_eq!(outstanding.turn_id, turn);
    assert_eq!(outstanding.machine_node_ids, vec![NODE.to_owned()]);
    let thread = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    let active = thread.active_turn.as_ref().unwrap();
    assert_eq!(active.turn_id, turn);
    assert!(
        active.stop_requested,
        "requested with the run's cancellation"
    );
    assert_eq!(state_of(&h, WATCHES, &watch_id).await, "waiting");
    assert_eq!(state_of(&h, JOBS, &job_id).await, "running");
    // The owner presses Stop again: the outstanding cancellation runs.
    let again = press_stop(&h, &row, &run).await;
    assert_eq!(again["outcome"], "stopped", "{again}");
    assert_eq!(again["run"]["state"], "cancelled");
    assert_eq!(state_of(&h, WATCHES, &watch_id).await, "cancelling");
    assert_eq!(state_of(&h, JOBS, &job_id).await, "finished");
    assert!(run_of(&h, &row.id, &run).await.turn_stop.is_none());
    assert_eq!(press_stop(&h, &row, &run).await["outcome"], "already_ended");
    h.finish().await;
}

/// Without a second press, the maintenance sweep finishes the cancellation.
#[tokio::test]
async fn the_sweep_finishes_a_turn_stop_left_outstanding() {
    let h = setup(
        "skill_run_stop_sweep",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    let live = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    let turn = turn_of(&live);
    let watch_id = watch(&h, &live, &turn).await;
    drop_after(
        "skill_run_stop_committed",
        stop_run(
            State(h.state.clone()),
            test_auth_user(OWNER),
            Path((row.id.clone(), run.clone())),
        ),
    )
    .await;
    assert!(run_of(&h, &row.id, &run).await.turn_stop.is_some());
    finish_outstanding_turn_stops(&h.state).await.unwrap();
    assert_eq!(state_of(&h, WATCHES, &watch_id).await, "cancelling");
    assert!(run_of(&h, &row.id, &run).await.turn_stop.is_none());
    h.finish().await;
}

/// The bound turn settles and a new turn is admitted between the commit and
/// the cancellation. The cancellation stays keyed to the run's turn: the new
/// turn is not asked to stop and its watch and job keep going, while the
/// old turn's are cancelled.
#[tokio::test]
async fn a_replacement_turn_admitted_before_the_cancellation_is_never_stopped() {
    let h = setup(
        "skill_run_stop_replaced",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    used_node(&h, &row).await;
    let live = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    let turn = turn_of(&live);
    let old_watch = watch(&h, &live, &turn).await;
    let old_job = job(&h, &live, &turn).await;
    let replacement = std::sync::Arc::new(Mutex::new(None::<(String, String, String)>));
    let admitted = replacement.clone();
    let state = h.state.clone();
    let thread = row.id.clone();
    resume_after(
        "skill_run_stop_committed",
        stop_run(
            State(h.state.clone()),
            test_auth_user(OWNER),
            Path((row.id.clone(), run.clone())),
        ),
        async {
            settle(&h, &thread).await;
            let mut start = engine::TurnStart::from(&engine::TurnRequest {
                acknowledgement_id: None,
                retry_of: None,
                attachment_ids: Vec::new(),
                agent_id: None,
                conversation_id: Some(thread.clone()),
                text: "something else".into(),
                model: None,
                access_mode: None,
            });
            start.owner_instruction_source = Some(engine::OwnerInstructionSource::FirstPartyOwner);
            let next = engine::begin_turn(&state.db, OWNER, start, &state.encryption_keys)
                .await
                .unwrap();
            used_node(&h, &next).await;
            let next_turn = turn_of(&next);
            assert_ne!(next_turn, turn);
            let next_watch = watch(&h, &next, &next_turn).await;
            let next_job = job(&h, &next, &next_turn).await;
            *admitted.lock().await = Some((next_turn, next_watch, next_job));
        },
    )
    .await;
    let (next_turn, next_watch, next_job) = replacement.lock().await.clone().unwrap();
    let current = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    let active = current.active_turn.as_ref().unwrap();
    assert_eq!(active.turn_id, next_turn);
    assert!(!active.stop_requested, "the new turn is never stopped");
    assert_eq!(state_of(&h, WATCHES, &next_watch).await, "waiting");
    assert_eq!(state_of(&h, JOBS, &next_job).await, "running");
    assert_eq!(state_of(&h, WATCHES, &old_watch).await, "cancelling");
    assert_eq!(state_of(&h, JOBS, &old_job).await, "finished");
    let ended = run_of(&h, &row.id, &run).await;
    assert_eq!(ended.state, RunState::Cancelled);
    assert!(ended.turn_stop.is_none());
    h.finish().await;
}
