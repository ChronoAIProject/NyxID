//! A skill run's Stop and its bound turn (#2331): the exact turn's stop flag
//! is set in the transaction that cancels the run (the one durable fact), and
//! the chat Stop's transport cancellation for that turn follows, best effort
//! and keyed to it.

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

/// The process stops right after the Stop transaction commits. What survives
/// is what a chat Stop leaves at the same point: the exact turn carries the
/// stop flag (here committed together with the run's cancellation) and its
/// transports are not cancelled yet. The flagged turn then ends `cancelled`
/// through the ordinary paths, even when its worker reports success, and its
/// own cleanup cancels the machine work it used.
#[tokio::test]
async fn a_stop_that_dies_after_its_commit_leaves_a_flagged_turn_that_ends_cancelled() {
    let h = setup(
        "skill_run_stop_crash",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    // The worker's snapshot is taken at admission, before its machine calls
    // add nodes to the stored turn.
    let admitted = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    used_node(&h, &row).await;
    let turn = turn_of(&admitted);
    let job_id = job(&h, &admitted, &turn).await;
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
    let thread = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    let active = thread.active_turn.as_ref().unwrap();
    assert_eq!(active.turn_id, turn);
    assert!(active.stop_requested, "set with the run's cancellation");
    assert_eq!(state_of(&h, JOBS, &job_id).await, "running");
    // The worker sees the flag and ends `cancelled`: its own cleanup.
    crate::services::assistant_nyxagent_runtime::cancel_own_machine_work(
        &h.state, &admitted, &turn,
    )
    .await
    .unwrap();
    assert_eq!(state_of(&h, JOBS, &job_id).await, "finished");
    // Whatever the worker reports, the flagged turn settles as cancelled.
    settle(&h, &row.id).await;
    let history = engine::messages(&h.state.db, OWNER, &row.id, 20, None)
        .await
        .unwrap();
    let reply = history
        .iter()
        .rev()
        .find(|message| message.role == "assistant")
        .unwrap();
    assert_eq!(reply.error_code.as_deref(), Some("cancelled"));
    assert_eq!(run_of(&h, &row.id, &run).await.state, RunState::Cancelled);
    h.finish().await;
}

/// A repeated Stop on the stopped run reruns the exact turn's cancellation
/// while that turn is still the conversation's active turn with its stop
/// flag set (here the first Stop's process stopped after its commit), and
/// answers `already_ended` once the turn has ended.
#[tokio::test]
async fn a_repeated_stop_reruns_the_cancellation_only_while_its_turn_is_stopping() {
    let h = setup(
        "skill_run_stop_repeat",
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
    assert_eq!(state_of(&h, WATCHES, &watch_id).await, "waiting");
    assert_eq!(state_of(&h, JOBS, &job_id).await, "running");
    let again = press_stop(&h, &row, &run).await;
    assert_eq!(again["outcome"], "stopped", "{again}");
    assert_eq!(again["run"]["state"], "cancelled");
    assert_eq!(state_of(&h, WATCHES, &watch_id).await, "cancelling");
    assert_eq!(state_of(&h, JOBS, &job_id).await, "finished");
    // Still stopping: another press reruns the idempotent cancellation.
    assert_eq!(press_stop(&h, &row, &run).await["outcome"], "stopped");
    assert_eq!(state_of(&h, WATCHES, &watch_id).await, "cancelling");
    stopped_turn_ends(&h, &row).await;
    assert_eq!(press_stop(&h, &row, &run).await["outcome"], "already_ended");
    let ended = run_of(&h, &row.id, &run).await;
    assert_eq!(ended.state, RunState::Cancelled);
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
    assert_eq!(run_of(&h, &row.id, &run).await.state, RunState::Cancelled);
    // A repeated Stop finds another turn active: nothing is cancelled again.
    assert_eq!(press_stop(&h, &row, &run).await["outcome"], "already_ended");
    let current = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    assert!(!current.active_turn.as_ref().unwrap().stop_requested);
    assert_eq!(state_of(&h, WATCHES, &next_watch).await, "waiting");
    assert_eq!(state_of(&h, JOBS, &next_job).await, "running");
    h.finish().await;
}

// ── Stop retires the run's connect-link continuation ────────────────────

const LINKS: &str = crate::models::connect_link::COLLECTION_NAME;
const NYXBOT_WATCHES: &str = crate::models::nyxbot_channel::WATCHES_COLLECTION_NAME;

async fn new_link(h: &Harness) -> String {
    let link = uuid::Uuid::new_v4().to_string();
    let now = bson::DateTime::now();
    h.state
        .db
        .collection::<bson::Document>(LINKS)
        .insert_one(doc! {
            "_id": &link, "user_id": OWNER, "service_slug": "api-github",
            "service_id": uuid::Uuid::new_v4().to_string(), "token_hash": "hash",
            "status": "pending", "created_at": now,
            "expires_at": bson::DateTime::from_chrono(Utc::now() + chrono::Duration::minutes(15)),
        })
        .await
        .unwrap();
    link
}

/// What `nyx__connect_service` does in the thread's live turn: the hosted
/// link and its watch (marked in its insert when the turn is bound to an open
/// run) and, when `wait` (the run's step needs it), the step's wait.
async fn handed_out(h: &Harness, row: &AssistantConversation, wait: bool) -> String {
    let link = new_link(h).await;
    watched(h, row, &link).await;
    if wait {
        let chat = chat(h, &row.id).await;
        skill_runs::waits::connect_link(&h.state.db, &chat, &link)
            .await
            .unwrap();
    }
    link
}

/// The watch `nyx__connect_service` records for `link`, marked as production
/// marks it: from the chat's in-memory markers.
async fn watched(h: &Harness, row: &AssistantConversation, link: &str) {
    let chat = chat(h, &row.id).await;
    crate::handlers::nyxbot::watch_connect_link(
        &h.state.db,
        OWNER,
        &row.id,
        link,
        crate::services::nyxbot_watch_service::ReportProvenance::from_chat(&chat),
        skill_runs::waits::marks_link_watch(&chat),
    )
    .await
    .unwrap();
}

/// The owner finishes connecting: the connection exists either way.
async fn completed(h: &Harness, link: &str) {
    h.state
        .db
        .collection::<bson::Document>(LINKS)
        .update_one(doc! {"_id": link}, doc! {"$set": {"status": "completed"}})
        .await
        .unwrap();
}

async fn watch_row(h: &Harness, link: &str) -> bson::Document {
    h.state
        .db
        .collection::<bson::Document>(NYXBOT_WATCHES)
        .find_one(doc! {"connect_link_id": link})
        .await
        .unwrap()
        .unwrap()
}

/// Whether the watch of `link` has a wake queued in the thread: a durable or
/// fenced legacy wake (`watch:{watch}:…`), or a legacy publication of a link
/// no run waited on (its own event ID, naming the link in its text).
async fn continuation_queued(h: &Harness, row: &AssistantConversation, link: &str) -> bool {
    let watch = watch_row(h, link).await;
    let prefix = format!("watch:{}:", watch.get_str("_id").unwrap());
    let named = format!("connect_link_id {link}");
    engine::get(&h.state.db, OWNER, &row.id)
        .await
        .unwrap()
        .pending_events
        .iter()
        .any(|event| {
            event.id.starts_with(&prefix)
                || (event.kind == "connection_finished" && event.text.contains(&named))
        })
}

/// Durable wakes are on in this harness; `false` turns them off the way an
/// old replica in the fleet does (the legacy wake path).
async fn wake_path(h: &Harness, durable: bool) {
    if !durable {
        let old =
            crate::services::security_readiness_service::overlapping_test_replica(&h.state.db)
                .await;
        crate::services::security_readiness_service::remove_test_replica_capability(
            &h.state.db,
            &old,
            crate::services::assistant_wake_service::READINESS,
        )
        .await;
    }
    assert_eq!(
        crate::services::assistant_wake_service::enabled(&h.state.db)
            .await
            .unwrap(),
        durable
    );
}

/// A pending action card in the thread that Stop must leave alone.
async fn pending_card(h: &Harness, row: &AssistantConversation) -> bson::Document {
    let card = doc! {"_id": uuid::Uuid::new_v4().to_string(), "user_id": OWNER,
    "conversation_id": &row.id, "status": "pending", "kind": "action",
    "created_at": bson::DateTime::now()};
    h.state
        .db
        .collection::<bson::Document>(ACKS)
        .insert_one(card.clone())
        .await
        .unwrap();
    card
}

async fn same_card(h: &Harness, card: &bson::Document) {
    let now = h
        .state
        .db
        .collection::<bson::Document>(ACKS)
        .find_one(doc! {"_id": card.get_str("_id").unwrap()})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&now, card, "the action card is untouched");
}

/// The link completes while the run's turn is still working, so its wake is
/// queued; Stop drops exactly that wake and retires its watch. An unrelated
/// link's wake in the same thread, the pending action card and the
/// connection itself are untouched.
#[tokio::test]
async fn stop_drops_a_queued_link_continuation_on_both_wake_paths() {
    for durable in [true, false] {
        let h = setup(
            if durable {
                "skill_run_link_before_durable"
            } else {
                "skill_run_link_before_legacy"
            },
            crate::models::assistant_settings::AccessMode::Nyxmode,
        )
        .await;
        wake_path(&h, durable).await;
        let (row, run) = bound_run(&h).await;
        let link = handed_out(&h, &row, true).await;
        let other = handed_out(&h, &row, false).await;
        // Both were handed out by the bound turn, so both are born marked;
        // only `link` holds a step. A marked watch with no wait is harmless:
        // Stop leaves it, and it wakes the thread as any watch does.
        for id in [&link, &other] {
            assert_eq!(
                watch_row(&h, id).await.get_bool("skill_run_wait").ok(),
                Some(true)
            );
        }
        let card = pending_card(&h, &row).await;
        let waiting = run_of(&h, &row.id, &run).await;
        assert_eq!(waiting.steps[0].state, StepState::Waiting);
        completed(&h, &link).await;
        completed(&h, &other).await;
        crate::handlers::nyxbot::process_watches(&h.state)
            .await
            .unwrap();
        assert!(continuation_queued(&h, &row, &link).await);
        assert!(continuation_queued(&h, &row, &other).await);
        assert_eq!(press_stop(&h, &row, &run).await["outcome"], "stopped");
        assert!(
            !continuation_queued(&h, &row, &link).await,
            "durable={durable}"
        );
        assert_eq!(
            watch_row(&h, &link).await.get_str("status").unwrap(),
            "retired"
        );
        assert!(continuation_queued(&h, &row, &other).await);
        assert_ne!(
            watch_row(&h, &other).await.get_str("status").unwrap(),
            "retired"
        );
        same_card(&h, &card).await;
        let connection = h
            .state
            .db
            .collection::<bson::Document>(LINKS)
            .find_one(doc! {"_id": &link})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(connection.get_str("status").unwrap(), "completed");
        h.finish().await;
    }
}

/// Stop lands while the link's completion is being processed: after its
/// watch was claimed (and, on the durable path, its wake queued) and after
/// it settled. Either way no continuation survives the Stop.
#[tokio::test]
async fn stop_during_a_link_completion_leaves_no_continuation_on_both_wake_paths() {
    for (durable, site) in [
        (true, "connect_link_claimed"),
        (true, "watch_settled"),
        (false, "connect_link_claimed"),
        (false, "watch_settled"),
    ] {
        let h = setup(
            &format!(
                "skill_run_link_during_{}_{}",
                if durable { "durable" } else { "legacy" },
                if site == "watch_settled" {
                    "settled"
                } else {
                    "claimed"
                }
            ),
            crate::models::assistant_settings::AccessMode::Nyxmode,
        )
        .await;
        wake_path(&h, durable).await;
        let (row, run) = bound_run(&h).await;
        let link = handed_out(&h, &row, true).await;
        let card = pending_card(&h, &row).await;
        completed(&h, &link).await;
        resume_after(
            site,
            crate::handlers::nyxbot::process_watches(&h.state),
            async {
                assert_eq!(press_stop(&h, &row, &run).await["outcome"], "stopped");
            },
        )
        .await;
        assert!(
            !continuation_queued(&h, &row, &link).await,
            "durable={durable} site={site}"
        );
        assert_eq!(
            watch_row(&h, &link).await.get_str("status").unwrap(),
            "retired"
        );
        same_card(&h, &card).await;
        assert_eq!(run_of(&h, &row.id, &run).await.state, RunState::Cancelled);
        h.finish().await;
    }
}

/// The watch is born marked, so a completion processed before the run's
/// wait is recorded already uses the fenced publication. Recording the wait
/// then finds the link completed and records nothing, so a Stop at
/// `watch_settled` leaves that continuation (it was never the run's) and it
/// wakes the thread as any finished link does. With the wait recorded first,
/// the same interleaving drops it (above).
#[tokio::test]
async fn a_link_finished_before_its_wait_is_recorded_is_published_fenced_on_both_wake_paths() {
    for durable in [true, false] {
        let h = setup(
            if durable {
                "skill_run_link_early_durable"
            } else {
                "skill_run_link_early_legacy"
            },
            crate::models::assistant_settings::AccessMode::Nyxmode,
        )
        .await;
        wake_path(&h, durable).await;
        let (row, run) = bound_run(&h).await;
        let link = new_link(&h).await;
        watched(&h, &row, &link).await;
        assert_eq!(
            watch_row(&h, &link).await.get_bool("skill_run_wait").ok(),
            Some(true),
            "marked in its insert"
        );
        completed(&h, &link).await;
        let chat = chat(&h, &row.id).await;
        resume_after(
            "watch_settled",
            crate::handlers::nyxbot::process_watches(&h.state),
            async {
                skill_runs::waits::connect_link(&h.state.db, &chat, &link)
                    .await
                    .unwrap();
                let current = run_of(&h, &row.id, &run).await;
                assert!(
                    current
                        .steps
                        .iter()
                        .flat_map(|step| &step.waits)
                        .all(|wait| wait.id.as_deref() != Some(link.as_str())),
                    "no wait on a link that already completed"
                );
                assert_eq!(press_stop(&h, &row, &run).await["outcome"], "stopped");
            },
        )
        .await;
        assert_eq!(
            watch_row(&h, &link).await.get_str("status").unwrap(),
            "done"
        );
        assert!(
            continuation_queued(&h, &row, &link).await,
            "durable={durable}"
        );
        stopped_turn_ends(&h, &row).await;
        Box::pin(crate::handlers::assistant_team::wake(
            &h.state, OWNER, &row.id,
        ))
        .await;
        idle(&h, &row.id).await;
        assert!(
            asked(&h).await.contains(&format!("connect_link_id {link}")),
            "durable={durable}"
        );
        assert_eq!(run_of(&h, &row.id, &run).await.state, RunState::Cancelled);
        h.finish().await;
    }
}

/// The owner stops the run first and finishes the link later: the
/// connection completes, and nothing wakes the thread for it.
#[tokio::test]
async fn a_link_finished_after_stop_never_wakes_the_thread_on_both_wake_paths() {
    for durable in [true, false] {
        let h = setup(
            if durable {
                "skill_run_link_after_durable"
            } else {
                "skill_run_link_after_legacy"
            },
            crate::models::assistant_settings::AccessMode::Nyxmode,
        )
        .await;
        wake_path(&h, durable).await;
        let (row, run) = bound_run(&h).await;
        let link = handed_out(&h, &row, true).await;
        let other = handed_out(&h, &row, false).await;
        assert_eq!(press_stop(&h, &row, &run).await["outcome"], "stopped");
        settle(&h, &row.id).await;
        assert_eq!(
            watch_row(&h, &link).await.get_str("status").unwrap(),
            "retired"
        );
        assert_eq!(
            watch_row(&h, &other).await.get_str("status").unwrap(),
            "pending"
        );
        completed(&h, &link).await;
        crate::handlers::nyxbot::process_watches(&h.state)
            .await
            .unwrap();
        assert!(!continuation_queued(&h, &row, &link).await);
        assert_eq!(
            watch_row(&h, &link).await.get_str("status").unwrap(),
            "retired"
        );
        assert!(
            engine::get(&h.state.db, OWNER, &row.id)
                .await
                .unwrap()
                .active_turn
                .is_none(),
            "nothing woke the thread"
        );
        h.finish().await;
    }
}

/// The run's turn ends as Stopped (`cancelled`), as the worker or the forced
/// settlement records it after the owner pressed the chat's Stop.
async fn stopped_turn_ends(h: &Harness, row: &AssistantConversation) {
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
}

/// What the NyxAgent stand-in was asked, as text.
async fn asked(h: &Harness) -> String {
    serde_json::to_string(&*h.inputs.lock().await).unwrap()
}

/// The owner presses the chat's Stop (not the run's) while the step waits on
/// its link: settling the stopped turn cancels the run and retires its link
/// continuation in the same commit, whether the link completed before the
/// Stop (its queued wake is dropped) or after it (nothing is published). An
/// unrelated link in the same thread still wakes it.
#[tokio::test]
async fn the_chat_stop_retires_the_runs_link_continuation_on_both_wake_paths() {
    for (durable, completed_first) in [(true, true), (true, false), (false, true), (false, false)] {
        let h = setup(
            &format!(
                "skill_run_chat_stop_link_{}_{}",
                if durable { "durable" } else { "legacy" },
                if completed_first { "before" } else { "after" }
            ),
            crate::models::assistant_settings::AccessMode::Nyxmode,
        )
        .await;
        wake_path(&h, durable).await;
        let (row, run) = bound_run(&h).await;
        let link = handed_out(&h, &row, true).await;
        let other = handed_out(&h, &row, false).await;
        let card = pending_card(&h, &row).await;
        if completed_first {
            completed(&h, &link).await;
            crate::handlers::nyxbot::process_watches(&h.state)
                .await
                .unwrap();
            assert!(continuation_queued(&h, &row, &link).await);
        }
        Box::pin(crate::handlers::assistant_nyxagent::stop(
            State(h.state.clone()),
            test_auth_user(OWNER),
            Path(row.id.clone()),
        ))
        .await
        .unwrap();
        stopped_turn_ends(&h, &row).await;
        let ended = run_of(&h, &row.id, &run).await;
        assert_eq!(ended.state, RunState::Cancelled, "durable={durable}");
        assert_eq!(
            watch_row(&h, &link).await.get_str("status").unwrap(),
            "retired"
        );
        assert!(!continuation_queued(&h, &row, &link).await);
        same_card(&h, &card).await;
        // Later: the link completes (again a no-op if it already had), and an
        // unrelated link completes and wakes the thread as before.
        completed(&h, &link).await;
        completed(&h, &other).await;
        crate::handlers::nyxbot::process_watches(&h.state)
            .await
            .unwrap();
        idle(&h, &row.id).await;
        let input = asked(&h).await;
        assert!(
            !input.contains(&format!("connect_link_id {link}")),
            "durable={durable}"
        );
        assert!(
            input.contains(&format!("connect_link_id {other}")),
            "durable={durable}"
        );
        h.finish().await;
    }
}

/// A run whose pin is gone is cancelled when the next turn is admitted. If
/// that turn was woken by the run's own link completion, the admission drops
/// that continuation with the run: the agent is never asked to continue it.
#[tokio::test]
async fn a_run_cancelled_at_admission_drops_its_link_continuation_on_both_wake_paths() {
    for durable in [true, false] {
        let h = setup(
            if durable {
                "skill_run_admission_link_durable"
            } else {
                "skill_run_admission_link_legacy"
            },
            crate::models::assistant_settings::AccessMode::Nyxmode,
        )
        .await;
        wake_path(&h, durable).await;
        let (row, run) = bound_run(&h).await;
        let link = handed_out(&h, &row, true).await;
        settle(&h, &row.id).await;
        set_pins(&h, row.agent_id.as_deref().unwrap(), Vec::new()).await;
        completed(&h, &link).await;
        crate::handlers::nyxbot::process_watches(&h.state)
            .await
            .unwrap();
        idle(&h, &row.id).await;
        let ended = run_of(&h, &row.id, &run).await;
        assert_eq!(ended.state, RunState::Cancelled, "durable={durable}");
        assert!(ended.steps.iter().any(|step| {
            step.outcome
                .as_ref()
                .is_some_and(|o| o.code == "pin_removed")
        }));
        assert_eq!(
            watch_row(&h, &link).await.get_str("status").unwrap(),
            "retired"
        );
        assert!(!continuation_queued(&h, &row, &link).await);
        assert!(
            !asked(&h).await.contains(&format!("connect_link_id {link}")),
            "durable={durable}"
        );
        h.finish().await;
    }
}

/// Threads where no skill run waited on the link keep the legacy wake path's
/// publication exactly: settle, then queue one `connection_finished` event
/// with its own event ID and the same text, once (a second pass finds the
/// watch done). That holds for a watch shaped as older binaries wrote it.
#[tokio::test]
async fn a_link_no_run_waited_on_publishes_exactly_as_before_on_the_legacy_path() {
    let h = setup(
        "skill_run_link_unchanged_legacy",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    wake_path(&h, false).await;
    // The owner's thread, busy with an ordinary turn and no skill run.
    let row = live_thread(&h).await;
    let link = handed_out(&h, &row, false).await;
    // Unmarked: the watch has the shape older binaries wrote.
    assert!(watch_row(&h, &link).await.get("skill_run_wait").is_none());
    // A watch as written before this change.
    let older = new_link(&h).await;
    let now = Utc::now();
    h.state
        .db
        .collection::<bson::Document>(NYXBOT_WATCHES)
        .insert_one(
            doc! {"_id": uuid::Uuid::new_v4().to_string(), "user_id": OWNER,
            "conversation_id": &row.id, "kind": "connect_link", "connect_link_id": &older,
            "status": "pending", "created_at": bson::DateTime::from_chrono(now),
            "expires_at": bson::DateTime::from_chrono(now + chrono::Duration::hours(1))},
        )
        .await
        .unwrap();
    completed(&h, &link).await;
    completed(&h, &older).await;
    for _ in 0..2 {
        crate::handlers::nyxbot::process_watches(&h.state)
            .await
            .unwrap();
    }
    let queued = engine::get(&h.state.db, OWNER, &row.id)
        .await
        .unwrap()
        .pending_events;
    for id in [&link, &older] {
        let events: Vec<_> = queued
            .iter()
            .filter(|event| event.text.contains(&format!("connect_link_id {id}")))
            .collect();
        assert_eq!(events.len(), 1, "one event per watch");
        let event = events[0];
        assert_eq!(event.kind, "connection_finished");
        assert_eq!(
            event.text,
            format!(
                "The user finished connecting api-github (connect_link_id {id}). Continue the task \
                that needed it now; do not ask them to confirm."
            )
        );
        assert!(uuid::Uuid::parse_str(&event.id).is_ok(), "its own event ID");
        assert!(!event.id.starts_with("watch:"));
        assert_eq!(watch_row(&h, id).await.get_str("status").unwrap(), "done");
    }
    h.finish().await;
}

// ── A cancelled turn's own cleanup never reaches the next turn ──────────

/// A turn's runtime ends `cancelled` only after something else settled it
/// (its fence was lost) and the owner's next message was admitted. Its
/// machine cleanup is keyed to that turn: the new turn is not asked to stop
/// and its job keeps running, while the old turn's job is finished.
#[tokio::test]
async fn a_late_cancelled_turn_never_stops_the_next_turn() {
    let h = setup(
        "runtime_cancel_own_turn",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    // The snapshot the turn's runtime holds is taken at admission, before
    // its machine calls add nodes to the stored turn.
    let started = live_thread(&h).await;
    let row = started.clone();
    used_node(&h, &row).await;
    assert!(
        started
            .active_turn
            .as_ref()
            .unwrap()
            .machine_node_ids
            .is_empty()
    );
    let first = turn_of(&started);
    let first_job = job(&h, &started, &first).await;
    settle(&h, &row.id).await;
    let mut message = engine::TurnStart::from(&engine::TurnRequest {
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: Vec::new(),
        agent_id: None,
        conversation_id: Some(row.id.clone()),
        text: "and one more thing".into(),
        model: None,
        access_mode: None,
    });
    message.owner_instruction_source = Some(engine::OwnerInstructionSource::FirstPartyOwner);
    let next = engine::begin_turn(&h.state.db, OWNER, message, &h.state.encryption_keys)
        .await
        .unwrap();
    let second = turn_of(&next);
    let second_job = job(&h, &next, &second).await;
    crate::services::assistant_nyxagent_runtime::cancel_own_machine_work(
        &h.state, &started, &first,
    )
    .await
    .unwrap();
    let current = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    let active = current.active_turn.as_ref().unwrap();
    assert_eq!(active.turn_id, second);
    assert!(!active.stop_requested, "the next turn is not stopped");
    assert_eq!(state_of(&h, JOBS, &second_job).await, "running");
    assert_eq!(state_of(&h, JOBS, &first_job).await, "finished");
    h.finish().await;
}
