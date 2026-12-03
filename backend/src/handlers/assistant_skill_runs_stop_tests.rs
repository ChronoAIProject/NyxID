//! A skill run's Stop and its bound turn (#2331): the exact turn's stop flag
//! and enrolled task revocation commit with the run cancellation;
//! the chat Stop's transport cancellation for that turn follows, best effort
//! and keyed to it.

use super::*;
use crate::{
    models::{
        assistant_conversation::TurnOrigin,
        async_service_operation::{AsyncOperationContract, COLLECTION_NAME as WATCHES},
        machine_job::COLLECTION_NAME as JOBS,
    },
    services::durable_wake_tests::{drop_after, resume_after},
};

#[path = "assistant_skill_runs_recovery_stop_tests.rs"]
mod recovery;

/// An async watch `turn` submitted that is still waiting on the service. It
/// has no cancel operation, so cancelling it never calls the service.
async fn watch(h: &Harness, row: &AssistantConversation, turn: &str) -> String {
    use crate::services::{async_service_operation as operations, mcp_service::*};
    let contract = AsyncOperationContract {
        presentation: None,
        status_operation: "status".into(),
        result_operation: "result".into(),
        cancel_operation: None,
        id_field: "/id".into(),
        id_parameter: "id".into(),
        status_field: "/status".into(),
        success_states: vec!["done".into()],
        failure_states: vec!["failed".into()],
        error_field: None,
    };
    let endpoint = |name: &str, method: &str, path: &str| McpToolEndpoint {
        attachment_input: None,
        async_operation: None,
        target_id: None,
        endpoint_id: name.into(),
        name: name.into(),
        description: None,
        method: method.into(),
        path: path.into(),
        parameters: Some(json!([{"name":"id","in":"path","required":true}])),
        request_body_schema: None,
        request_content_type: None,
        request_body_required: false,
        response_description: None,
        response: Default::default(),
    };
    let mut submit = endpoint("submit", "POST", "/jobs");
    submit.async_operation = Some(contract);
    let service = McpToolService {
        workspace_destinations_pending: false,
        service_id: "test-service".into(),
        service_name: "Async".into(),
        service_slug: "async".into(),
        description: None,
        service_category: "external".into(),
        endpoints: vec![
            submit,
            endpoint("status", "GET", "/jobs/{id}"),
            endpoint("result", "GET", "/jobs/{id}/result"),
        ],
        durable_endpoint_metadata: Default::default(),
        source: McpToolSource::Internal,
        executable: true,
        is_generic_proxy: false,
        invalid_openapi_contract: false,
        recommended_skills: vec![],
        recommended_skill_refs: None,
        skills_revision: None,
        proxy_operation_policy: None,
    };
    let authority = chat(h, &row.id).await;
    assert_eq!(authority.turn_id.as_deref(), Some(turn));
    let watch = operations::reserve(&h.state.db, &authority, &service, &service.endpoints[0])
        .await
        .unwrap();
    operations::submitted(
        &h.state,
        &watch,
        &Ok(McpToolExecutionOutcome::Response(
            ToolResponse::execution_receipt(
                200,
                json!({"id":uuid::Uuid::new_v4().to_string()}).to_string(),
            ),
        )),
    )
    .await
    .unwrap();
    watch.id
}

/// A machine job `turn` issued that is still running.
async fn machine_fixture(
    h: &Harness,
    row: &AssistantConversation,
) -> crate::services::assistant_authority_tests::Fixture {
    crate::services::assistant_authority_tests::Fixture {
        state: h.state.clone(),
        owner: OWNER.into(),
        row: row.clone(),
        chat: chat(h, &row.id).await,
        auth: test_auth_user(OWNER),
        nyxbot_thread: row.id.clone(),
    }
}

async fn machine_node(h: &Harness, row: &AssistantConversation) -> crate::models::node::Node {
    let nodes = h
        .state
        .db
        .collection::<crate::models::node::Node>(crate::models::node::COLLECTION_NAME);
    if let Some(node) = nodes.find_one(doc! {"user_id":OWNER}).await.unwrap() {
        return node;
    }
    crate::services::machine_integration_tests::node(&machine_fixture(h, row).await, OWNER).await
}

async fn job(h: &Harness, row: &AssistantConversation, turn: &str) -> String {
    let authority = chat(h, &row.id).await;
    assert_eq!(authority.turn_id.as_deref(), Some(turn));
    let node = machine_node(h, row).await;
    crate::services::machine_service::issue_job(&h.state.db, &authority, &node, 300, vec![])
        .await
        .unwrap()
        .id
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
    let node = machine_node(h, row).await;
    crate::services::machine_service::admit_turn_operation(
        &h.state.db,
        &chat(h, &row.id).await,
        &node,
    )
    .await
    .unwrap();
}

fn turn_of(row: &AssistantConversation) -> String {
    row.active_turn.as_ref().unwrap().turn_id.clone()
}

/// Drop post-commit work, then explicitly exercise the cleanup helper and
/// ordinary settlement. This proves durable flagging, not crash recovery.
#[tokio::test]
async fn a_stop_commit_flags_the_turn_and_manual_cleanup_and_settlement_remain_possible() {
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
    crate::services::machine_service::cancel_cancelled_turn(&h.state, OWNER, &admitted.id, &turn)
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
    assert_eq!(state_of(&h, WATCHES, &watch_id).await, "cancelled");
    assert_eq!(state_of(&h, JOBS, &job_id).await, "finished");
    // Still stopping: another press reruns the idempotent cancellation.
    assert_eq!(press_stop(&h, &row, &run).await["outcome"], "stopped");
    assert_eq!(state_of(&h, WATCHES, &watch_id).await, "cancelled");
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
    assert_eq!(state_of(&h, WATCHES, &old_watch).await, "cancelled");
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

pub(super) async fn new_link(h: &Harness) -> String {
    new_link_record(h).await.link.id
}

async fn new_link_record(h: &Harness) -> crate::services::connect_link_service::CreatedLink {
    use crate::services::connect_link_service::{self as links, CreateInput};
    if h.state
        .db
        .collection::<DownstreamService>(SERVICES)
        .find_one(doc! {"slug":"api-github"})
        .await
        .unwrap()
        .is_none()
    {
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.id = uuid::Uuid::new_v4().to_string();
        service.slug = "api-github".into();
        service.is_active = true;
        service.service_type = "http".into();
        crate::services::catalog_skill_service::create(
            &h.state.db,
            &service,
            OWNER,
            &Default::default(),
            &uuid::Uuid::new_v4().to_string(),
            "skill-run-connect-fixture",
        )
        .await
        .unwrap();
    }
    links::create(
        &h.state.db,
        CreateInput {
            user_id: OWNER.into(),
            service_slug: "api-github".into(),
            use_platform_key: None,
            assistant_intent_locked: false,
            scopes: vec![],
            label: None,
            endpoint_url: None,
            requested_by: None,
            callback_url: None,
            ttl_secs: None,
            oauth_client_id: None,
        },
    )
    .await
    .unwrap()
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
pub(super) async fn watched(h: &Harness, row: &AssistantConversation, link: &str) {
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

/// A watch created outside the run's bound authority (legacy caller).
async fn unrelated_link(h: &Harness, row: &AssistantConversation) -> String {
    let link = new_link(h).await;
    crate::handlers::nyxbot::watch_connect_link(
        &h.state.db,
        OWNER,
        &row.id,
        &link,
        crate::services::nyxbot_watch_service::ReportProvenance::LEGACY,
        None,
    )
    .await
    .unwrap();
    link
}

/// The owner finishes connecting: the connection exists either way.
pub(super) async fn completed(h: &Harness, link: &str) {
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
    let authority = chat(h, &row.id).await;
    let arguments = json!({"operation":"unrelated"});
    let card = acks::request(
        &h.state.db,
        &authority,
        acks::Request {
            kind: "action",
            service: None,
            tool: Some("test_unrelated_action"),
            arguments: Some(&arguments),
            summary: "Unrelated pending action",
            platform: false,
        },
    )
    .await
    .unwrap();
    bson::to_document(&card).unwrap()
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
        let other = unrelated_link(&h, &row).await;
        // The run owns the first watch; the other was created by an
        // unrelated legacy caller and retains its existing behavior.
        for id in [&link] {
            assert_eq!(
                watch_row(&h, id).await.get_str("skill_run_id").ok(),
                Some(run.as_str())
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
        let settled_watch = watch_row(&h, &link).await;
        assert_eq!(settled_watch.get_str("status"), Ok("done"));
        assert_eq!(press_stop(&h, &row, &run).await["outcome"], "stopped");
        assert!(
            !continuation_queued(&h, &row, &link).await,
            "durable={durable}"
        );
        assert_eq!(watch_row(&h, &link).await, settled_watch);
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

#[tokio::test]
async fn stop_preserves_failed_watch_diagnostics_and_removes_queued_wakes() {
    use crate::models::nyxbot_channel::NyxbotWatch;
    use crate::services::{assistant_wake_service, nyxbot_watch_service};

    for durable in [true, false] {
        let h = setup(
            "skill_run_failed_watch_stop",
            crate::models::assistant_settings::AccessMode::Nyxmode,
        )
        .await;
        wake_path(&h, durable).await;
        let (row, run) = bound_run(&h).await;
        let link = handed_out(&h, &row, false).await;
        completed(&h, &link).await;
        if durable {
            drop_after(
                "connect_link_claimed",
                crate::handlers::nyxbot::process_watches(&h.state),
            )
            .await;
        }
        let claimed: NyxbotWatch = bson::from_document(watch_row(&h, &link).await).unwrap();
        let publish = || async {
            if durable {
                assistant_wake_service::watch::settle(
                    &h.state.db,
                    &claimed,
                    "connection_finished",
                    Some("upstream_failed"),
                    None,
                )
                .await
                .unwrap()
            } else {
                let mut event = nyxbot_watch_service::watch_event(
                    &claimed,
                    "connection_finished",
                    "Connection failed".into(),
                );
                event.id = format!("watch:{}:legacy", claimed.id);
                nyxbot_watch_service::settle_and_publish(
                    &h.state.db,
                    &claimed,
                    Some("upstream_failed"),
                    event,
                )
                .await
                .unwrap()
            }
        };
        assert!(publish().await);
        let failed = watch_row(&h, &link).await;
        assert_eq!(failed.get_str("status"), Ok("failed"));
        assert_eq!(failed.get_str("last_error"), Ok("upstream_failed"));
        assert!(continuation_queued(&h, &row, &link).await);
        assert_eq!(press_stop(&h, &row, &run).await["outcome"], "stopped");
        assert_eq!(watch_row(&h, &link).await, failed);
        assert!(!continuation_queued(&h, &row, &link).await);
        // A late publisher must also preserve the settled diagnostic.
        assert!(!publish().await);
        assert_eq!(watch_row(&h, &link).await, failed);
        assert!(!continuation_queued(&h, &row, &link).await);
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
        (false, "connect_link_pending"),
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
            if site == "watch_settled" {
                "done"
            } else {
                "retired"
            }
        );
        same_card(&h, &card).await;
        assert_eq!(run_of(&h, &row.id, &run).await.state, RunState::Cancelled);
        h.finish().await;
    }
}

/// Ownership is fixed at insert: completion before wait registration does
/// not allow a continuation to survive Stop on either wake path.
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
            watch_row(&h, &link).await.get_str("skill_run_id").ok(),
            Some(run.as_str()),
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
            !continuation_queued(&h, &row, &link).await,
            "durable={durable}"
        );
        stopped_turn_ends(&h, &row).await;
        Box::pin(crate::handlers::assistant_team::wake(
            &h.state, OWNER, &row.id,
        ))
        .await;
        idle(&h, &row.id).await;
        assert!(
            !asked(&h).await.contains(&format!("connect_link_id {link}")),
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
        let other = unrelated_link(&h, &row).await;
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
        let other = unrelated_link(&h, &row).await;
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
            if completed_first { "done" } else { "retired" }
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
            "done"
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
    assert!(watch_row(&h, &link).await.get("skill_run_id").is_none());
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
    let replacement = std::sync::Arc::new(Mutex::new(None));
    resume_after(
        "cancelled_machine_after_fence",
        crate::services::machine_service::cancel_runtime_turn(&h.state, &started),
        async {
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
            message.owner_instruction_source =
                Some(engine::OwnerInstructionSource::FirstPartyOwner);
            let next = engine::begin_turn(&h.state.db, OWNER, message, &h.state.encryption_keys)
                .await
                .unwrap();
            let second = turn_of(&next);
            let second_job = job(&h, &next, &second).await;
            *replacement.lock().await = Some((second, second_job));
        },
    )
    .await;
    let (second, second_job) = replacement.lock().await.clone().unwrap();
    let current = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    let active = current.active_turn.as_ref().unwrap();
    assert_eq!(active.turn_id, second);
    assert!(!active.stop_requested, "the next turn is not stopped");
    assert_eq!(state_of(&h, JOBS, &second_job).await, "running");
    assert_eq!(state_of(&h, JOBS, &first_job).await, "finished");
    h.finish().await;
}

/// The task revocation survives even when post-commit transport work never
/// runs, and when settlement occurs before that work starts.
#[tokio::test]
async fn enrolled_skill_stop_commits_root_and_descendant_revocation() {
    use crate::services::execution_permission_dispatch::{phase_b_tests, tasks};
    for settle_first in [false, true] {
        let h = setup(
            "skill_run_stop_task_transaction",
            crate::models::assistant_settings::AccessMode::Nyxmode,
        )
        .await;
        phase_b_tests::enroll(&h.state.db, OWNER).await;
        let (row, run) = bound_run_enrollment(&h, true).await;
        let parent_chat = chat(&h, &row.id).await;
        let task = parent_chat.execution_task.clone().unwrap();
        let mut child = engine::TurnStart::from(&engine::TurnRequest {
            conversation_id: None,
            text: "delegate".into(),
            agent_id: None,
            model: None,
            access_mode: None,
            attachment_ids: vec![],
            acknowledgement_id: None,
            retry_of: None,
        });
        child.origin = TurnOrigin::Orchestrator;
        child.execution_parent = tasks::parent(&parent_chat);
        let child = engine::begin_turn(&h.state.db, OWNER, child, &h.state.encryption_keys)
            .await
            .unwrap();
        let mut event = team::event("subagent_settled", "task event".into(), None);
        event.execution_task = Some(task.clone());
        engine::push_events(&h.state.db, OWNER, &child.id, vec![event])
            .await
            .unwrap();
        drop_after(
            "skill_run_stop_committed",
            stop_run(
                State(h.state.clone()),
                test_auth_user(OWNER),
                Path((row.id.clone(), run.clone())),
            ),
        )
        .await;
        if settle_first {
            settle(&h, &row.id).await;
        }
        let root = h
            .state
            .db
            .collection::<bson::Document>(tasks::collection(&task.task))
            .find_one(doc! {"_id":&task.task.root_id})
            .await
            .unwrap()
            .unwrap();
        let root = root.get_document("execution_task").unwrap();
        assert_eq!(root.get_bool("cancelled"), Ok(true));
        assert_eq!(root.get_i64("epoch"), Ok(task.epoch + 1));
        let child = engine::get(&h.state.db, OWNER, &child.id).await.unwrap();
        assert!(child.active_turn.as_ref().unwrap().stop_requested);
        assert!(
            child
                .pending_events
                .iter()
                .all(|e| e.execution_task.is_none())
        );
        if settle_first {
            stop_bound_turn(
                &h.state,
                OWNER,
                &row.id,
                parent_chat.turn_id.as_deref().unwrap(),
            )
            .await
            .unwrap();
        }
        let root = h
            .state
            .db
            .collection::<bson::Document>(tasks::collection(&task.task))
            .find_one(doc! {"_id":&task.task.root_id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            root.get_document("execution_task")
                .unwrap()
                .get_i64("epoch"),
            Ok(task.epoch + 1)
        );
        h.finish().await;
    }
}

#[tokio::test]
async fn owned_link_watches_obey_cancellation_before_wait_or_after_insert_and_resume() {
    for durable in [true, false] {
        for insert_after_stop in [true, false] {
            let h = setup(
                "skill_run_owned_link_race",
                crate::models::assistant_settings::AccessMode::Nyxmode,
            )
            .await;
            wake_path(&h, durable).await;
            let (row, run) = bound_run(&h).await;
            let authority = chat(&h, &row.id).await;
            let link = new_link(&h).await;
            if !insert_after_stop {
                watched(&h, &row, &link).await;
            }
            assert_eq!(press_stop(&h, &row, &run).await["outcome"], "stopped");
            if insert_after_stop {
                crate::handlers::nyxbot::watch_connect_link(
                    &h.state.db,
                    OWNER,
                    &row.id,
                    &link,
                    crate::services::nyxbot_watch_service::ReportProvenance::from_chat(&authority),
                    skill_runs::waits::marks_link_watch(&authority),
                )
                .await
                .unwrap();
            }
            completed(&h, &link).await;
            crate::handlers::nyxbot::process_watches(&h.state)
                .await
                .unwrap();
            assert_eq!(watch_row(&h, &link).await.get_str("status"), Ok("retired"));
            assert!(!continuation_queued(&h, &row, &link).await);
            h.finish().await;
        }
        let h = setup(
            "skill_run_owned_link_resumed",
            crate::models::assistant_settings::AccessMode::Nyxmode,
        )
        .await;
        wake_path(&h, durable).await;
        let (row, run) = bound_run(&h).await;
        let authority = chat(&h, &row.id).await;
        press_stop(&h, &row, &run).await;
        let cancelled = run_of(&h, &row.id, &run).await;
        skill_runs::runs::queue_resume(
            &h.state.db,
            &cancelled,
            ResumeKind::Resume,
            &uuid::Uuid::new_v4().to_string(),
        )
        .await
        .unwrap();
        // Resume reopens the run while it is queued, before the next admission.
        let link = new_link(&h).await;
        crate::handlers::nyxbot::watch_connect_link(
            &h.state.db,
            OWNER,
            &row.id,
            &link,
            crate::services::nyxbot_watch_service::ReportProvenance::from_chat(&authority),
            skill_runs::waits::marks_link_watch(&authority),
        )
        .await
        .unwrap();
        completed(&h, &link).await;
        crate::handlers::nyxbot::process_watches(&h.state)
            .await
            .unwrap();
        assert_eq!(watch_row(&h, &link).await.get_str("status"), Ok("done"));
        assert!(continuation_queued(&h, &row, &link).await);
        h.finish().await;
    }
}

#[tokio::test]
async fn skill_stop_retries_conversation_cancel_after_failed_node_delivery() {
    let h = setup(
        "skill_run_stop_detached_machine",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    let mut node = machine_node(&h, &row).await;
    node.machine.as_mut().unwrap().exact_cancel = true;
    h.state
        .db
        .collection::<crate::models::node::Node>(crate::models::node::COLLECTION_NAME)
        .replace_one(doc! {"_id":&node.id}, &node)
        .await
        .unwrap();
    let job = job(
        &h,
        &row,
        &turn_of(&engine::get(&h.state.db, OWNER, &row.id).await.unwrap()),
    )
    .await;
    // No transport peer: first Cancel cannot reach the detached command.
    assert_eq!(press_stop(&h, &row, &run).await["outcome"], "stopped");
    assert_eq!(state_of(&h, JOBS, &job).await, "finished");
    let f = machine_fixture(&h, &row).await;
    let (peer, mut requests) =
        crate::services::machine_integration_tests::peer(&f, &node, json!({"ok":true})).await;
    assert_eq!(press_stop(&h, &row, &run).await["outcome"], "stopped");
    let cancel = requests.recv().await.unwrap();
    assert_eq!(cancel.operation, nyxid_machine::Operation::Cancel);
    assert_eq!(cancel.parameters["conversation_id"], row.id);
    peer.abort();
    h.finish().await;
}

#[tokio::test]
async fn owned_watch_of_a_run_evicted_by_retention_never_publishes() {
    for durable in [true, false] {
        let h = setup(
            "skill_runs_evicted_watch",
            crate::models::assistant_settings::AccessMode::Nyxmode,
        )
        .await;
        wake_path(&h, durable).await;
        let (row, run) = bound_run(&h).await;
        let authority = chat(&h, &row.id).await;
        let original = run_of(&h, &row.id, &run).await;
        let card = skill_runs::cards::get(&h.state.db, OWNER, &row.id, &original.card_id)
            .await
            .unwrap()
            .unwrap();
        let link = new_link(&h).await;
        press_stop(&h, &row, &run).await;
        // The in-flight call still holds the authority captured before Stop.
        crate::handlers::nyxbot::watch_connect_link(
            &h.state.db,
            OWNER,
            &row.id,
            &link,
            crate::services::nyxbot_watch_service::ReportProvenance::from_chat(&authority),
            skill_runs::waits::marks_link_watch(&authority),
        )
        .await
        .unwrap();
        for _ in 0..crate::models::assistant_skill_run::MAX_PER_THREAD {
            let next = skill_runs::runs::new_run(
                &card,
                &uuid::Uuid::new_v4().to_string(),
                authority.turn_id.as_deref().unwrap(),
                crate::models::assistant_skill_card::StartKind::Button,
                chrono::Utc::now(),
            );
            let context = (h.state.db.clone(), &next);
            crate::services::transaction_service::run_db_only(
                &h.state.db,
                &context,
                |tx, (db, next)| {
                    Box::pin(async move { skill_runs::runs::insert_in_session(db, tx, next).await })
                },
            )
            .await
            .unwrap();
            skill_runs::runs::stop(&h.state.db, OWNER, &row.id, &next.id)
                .await
                .unwrap();
        }
        assert!(
            skill_runs::runs::get(&h.state.db, OWNER, &row.id, &run)
                .await
                .unwrap()
                .is_none()
        );
        completed(&h, &link).await;
        crate::handlers::nyxbot::process_watches(&h.state)
            .await
            .unwrap();
        assert_eq!(watch_row(&h, &link).await.get_str("status"), Ok("retired"));
        assert!(!continuation_queued(&h, &row, &link).await);
        h.finish().await;
    }
}

#[tokio::test]
async fn owned_watch_keeps_its_atomic_claim_when_readiness_changes() {
    let h = setup(
        "skill_runs_watch_readiness_race",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, _) = bound_run(&h).await;
    let link = handed_out(&h, &row, false).await;
    for n in 0..engine::MAX_PENDING_EVENTS {
        let mut event = team::event("message", format!("Accepted message {n}"), None);
        event.source_event_ids = vec![uuid::Uuid::new_v4().to_string()];
        engine::push_events(&h.state.db, OWNER, &row.id, vec![event])
            .await
            .unwrap();
    }
    completed(&h, &link).await;
    crate::services::durable_wake_tests::resume_after(
        "connect_link_wake_path",
        crate::handlers::nyxbot::process_watches(&h.state),
        wake_path(&h, false),
    )
    .await;
    assert_eq!(watch_row(&h, &link).await.get_str("status"), Ok("pending"));
    assert!(!continuation_queued(&h, &row, &link).await);
    h.finish().await;
}

#[tokio::test]
async fn owned_legacy_watch_stays_pending_when_protected_queue_is_full_then_publishes_once() {
    let h = setup(
        "skill_runs_legacy_watch_queue",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    wake_path(&h, false).await;
    let (row, _) = bound_run(&h).await;
    let link = handed_out(&h, &row, false).await;
    for n in 0..engine::MAX_PENDING_EVENTS {
        let mut event = team::event("message", format!("Accepted message {n}"), None);
        event.source_event_ids = vec![uuid::Uuid::new_v4().to_string()];
        engine::push_events(&h.state.db, OWNER, &row.id, vec![event])
            .await
            .unwrap();
    }
    completed(&h, &link).await;
    crate::handlers::nyxbot::process_watches(&h.state)
        .await
        .unwrap();
    assert_eq!(watch_row(&h, &link).await.get_str("status"), Ok("pending"));
    assert!(!continuation_queued(&h, &row, &link).await);
    // Ordinary owner turns leave protected source questions queued. Event
    // admission removes one at a time, committing Drained when its source is
    // no longer retained (these queued references have no source rows).
    for remaining in (0..engine::MAX_PENDING_EVENTS).rev() {
        settle(&h, &row.id).await;
        let mut start = engine::TurnStart::from(&engine::TurnRequest {
            conversation_id: Some(row.id.clone()),
            text: String::new(),
            agent_id: None,
            model: None,
            access_mode: None,
            attachment_ids: vec![],
            acknowledgement_id: None,
            retry_of: None,
        });
        start.origin = crate::models::assistant_conversation::TurnOrigin::Event;
        assert!(matches!(
            engine::begin_turn(&h.state.db, OWNER, start, &h.state.encryption_keys).await,
            Err(AppError::Conflict(reason)) if reason == "No eligible pending events"
        ));
        assert_eq!(
            engine::get(&h.state.db, OWNER, &row.id)
                .await
                .unwrap()
                .pending_events
                .len(),
            remaining
        );
    }
    assert!(
        engine::get(&h.state.db, OWNER, &row.id)
            .await
            .unwrap()
            .pending_events
            .is_empty()
    );
    // Inspect the committed event before the wake worker can consume it.
    crate::services::durable_wake_tests::drop_after(
        "watch_settled",
        crate::handlers::nyxbot::process_watches(&h.state),
    )
    .await;
    assert_eq!(watch_row(&h, &link).await.get_str("status"), Ok("done"));
    let before = engine::get(&h.state.db, OWNER, &row.id)
        .await
        .unwrap()
        .pending_events;
    assert_eq!(
        before
            .iter()
            .filter(|event| event.id.starts_with("watch:"))
            .count(),
        1
    );
    crate::handlers::nyxbot::process_watches(&h.state)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(
            engine::get(&h.state.db, OWNER, &row.id)
                .await
                .unwrap()
                .pending_events
        )
        .unwrap(),
        serde_json::to_value(before).unwrap()
    );
    h.finish().await;
}

#[tokio::test]
async fn two_owned_legacy_watch_publishers_queue_exactly_one_event_and_settle_once() {
    use crate::models::nyxbot_channel::NyxbotWatch;
    use crate::services::nyxbot_watch_service;
    let h = setup(
        "skill_runs_legacy_watch_publishers",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    wake_path(&h, false).await;
    let (row, _) = bound_run(&h).await;
    let created = new_link_record(&h).await;
    let link = created.link.id.clone();
    watched(&h, &row, &link).await;
    let completed = crate::services::connect_link_service::complete(
        &h.state.db,
        &h.state.encryption_keys,
        OWNER,
        &created.raw_token,
        crate::services::connect_link_service::CompleteInput {
            credential: Some("fixture-key"),
            ..Default::default()
        },
        false,
    )
    .await
    .unwrap();
    assert!(matches!(
        completed,
        crate::services::connect_link_service::CompleteResult::Completed(_)
    ));
    let pending: NyxbotWatch = bson::from_document(watch_row(&h, &link).await).unwrap();
    assert_eq!(pending.status, "pending");
    assert!(pending.skill_run_id.is_some());
    let publish = |replica: &str| {
        let mut event = nyxbot_watch_service::watch_event(
            &pending,
            "connection_finished",
            "Connection finished".into(),
        );
        // Different event IDs ensure the watch's exact snapshot elects one publisher.
        event.id = format!("watch:{}:{replica}", pending.id);
        async {
            nyxbot_watch_service::settle_and_publish(&h.state.db, &pending, None, event)
                .await
                .unwrap()
        }
    };
    crate::services::durable_wake_tests::resume_after_n(
        "owned_legacy_watch_publish",
        async {
            assert!(!publish("loser").await);
        },
        1,
        async |_| {
            assert!(publish("winner").await);
        },
    )
    .await;
    let settled = watch_row(&h, &link).await;
    assert_eq!(settled.get_str("status"), Ok("done"));
    let events = engine::get(&h.state.db, OWNER, &row.id)
        .await
        .unwrap()
        .pending_events;
    let continuations: Vec<_> = events
        .iter()
        .filter(|event| event.id.starts_with("watch:"))
        .collect();
    assert_eq!(continuations.len(), 1);
    assert_eq!(continuations[0].id, format!("watch:{}:winner", pending.id));
    assert!(!publish("third").await);
    assert_eq!(watch_row(&h, &link).await, settled);
    assert_eq!(
        serde_json::to_value(
            engine::get(&h.state.db, OWNER, &row.id)
                .await
                .unwrap()
                .pending_events
        )
        .unwrap(),
        serde_json::to_value(events).unwrap()
    );
    h.finish().await;
}

#[tokio::test]
async fn stale_link_publishers_after_stop_of_resume_and_retry_cannot_reopen_the_run() {
    for durable in [true, false] {
        for kind in [ResumeKind::Resume, ResumeKind::Retry] {
            let h = setup(
                "skill_run_recovery_link_fence",
                crate::models::assistant_settings::AccessMode::Nyxmode,
            )
            .await;
            wake_path(&h, durable).await;
            let (first, run) = bound_run(&h).await;
            let first = engine::get(&h.state.db, OWNER, &first.id).await.unwrap();
            if kind == ResumeKind::Resume {
                settle(&h, &first.id).await;
            } else {
                engine::finish_turn(
                    &h.state.db,
                    &first,
                    &first.credential_api_key_id,
                    &uuid::Uuid::new_v4().to_string(),
                    &engine::TurnResult {
                        text: "failed".into(),
                        session_id: None,
                        response_id: None,
                        error: Some(engine::TurnError::internal("upstream_error", "test")),
                    },
                )
                .await
                .unwrap();
            }
            let ended = run_of(&h, &first.id, &run).await;
            skill_runs::runs::queue_resume(
                &h.state.db,
                &ended,
                kind,
                &uuid::Uuid::new_v4().to_string(),
            )
            .await
            .unwrap();
            let mut start = engine::TurnStart::from(&engine::TurnRequest {
                conversation_id: Some(first.id.clone()),
                text: String::new(),
                agent_id: None,
                model: None,
                access_mode: None,
                attachment_ids: vec![],
                acknowledgement_id: None,
                retry_of: None,
            });
            start.origin = TurnOrigin::Event;
            let recovered = engine::begin_turn(&h.state.db, OWNER, start, &h.state.encryption_keys)
                .await
                .unwrap();
            let link = handed_out(&h, &recovered, true).await;
            completed(&h, &link).await;
            let site = if durable {
                "connect_link_claimed"
            } else {
                "connect_link_pending"
            };
            let revision = std::sync::atomic::AtomicI64::new(-1);
            resume_after(
                site,
                crate::handlers::nyxbot::process_watches(&h.state),
                async {
                    press_stop(&h, &recovered, &run).await;
                    revision.store(
                        run_of(&h, &recovered.id, &run).await.revision,
                        std::sync::atomic::Ordering::SeqCst,
                    );
                },
            )
            .await;
            let after = run_of(&h, &recovered.id, &run).await;
            assert_eq!(
                after.state,
                crate::models::assistant_skill_run::RunState::Cancelled
            );
            assert_eq!(
                after.revision,
                revision.load(std::sync::atomic::Ordering::SeqCst)
            );
            assert!(!continuation_queued(&h, &recovered, &link).await);
            assert!(
                engine::get(&h.state.db, OWNER, &recovered.id)
                    .await
                    .unwrap()
                    .open_skill_run_id
                    .is_none()
            );
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn retained_skill_stop_fences_settlement_and_preserves_successor_resources() {
    use crate::services::execution_permission_dispatch::{phase_b_tests, tasks};
    const ARTIFACTS: &str = crate::models::generated_artifact::COLLECTION_NAME;
    for successor_retained in [false, true] {
        let h = setup(
            "skill_stop_retained_successor",
            crate::models::assistant_settings::AccessMode::Nyxmode,
        )
        .await;
        phase_b_tests::enroll(&h.state.db, OWNER).await;
        let (row, run) = bound_run_enrollment(&h, true).await;
        h.state
            .db
            .collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &row.id},
                doc! {"$set": {"active_turn.execution_permission_resume": true}},
            )
            .await
            .unwrap();
        let original = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
        assert!(
            crate::services::execution_permission_dispatch::proposals::retained_turn(&original)
        );
        let turn = turn_of(&original);
        let task = original
            .active_turn
            .as_ref()
            .unwrap()
            .execution_task
            .clone()
            .unwrap();
        let old_watch = watch(&h, &original, &turn).await;
        let old_job = job(&h, &original, &turn).await;
        let old_artifact = uuid::Uuid::new_v4().to_string();
        h.state.db.collection::<bson::Document>(ARTIFACTS).insert_one(doc! {
            "_id": &old_artifact,"user_id":OWNER,"conversation_id":&row.id,"turn_id":&turn,"state":"pending",
            "watch_id":&old_watch,"source_result_identity":"a".repeat(64),"artifact_index":0_i64
        }).await.unwrap();
        drop_after(
            "skill_run_stop_committed",
            stop_run(
                State(h.state.clone()),
                test_auth_user(OWNER),
                Path((row.id.clone(), run.clone())),
            ),
        )
        .await;
        let stopped = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
        assert!(stopped.active_turn.as_ref().unwrap().stop_requested);
        let raw_stopped = h
            .state
            .db
            .collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
            .find_one(doc! {"_id":&row.id})
            .await
            .unwrap()
            .unwrap();
        assert!(raw_stopped.get_i64("execution_dispatch_fence").unwrap() > 0);
        let root = h
            .state
            .db
            .collection::<bson::Document>(tasks::collection(&task.task))
            .find_one(doc! {"_id": &task.task.root_id})
            .await
            .unwrap()
            .unwrap();
        assert!(
            root.get_document("execution_task")
                .unwrap()
                .get_bool("cancelled")
                .unwrap()
        );
        // Exact retained settlement uses dev's task/worker/event dispatch fence.
        engine::stop_exact_turn(&h.state.db, OWNER, &row.id, &turn)
            .await
            .unwrap();
        assert!(
            engine::get(&h.state.db, OWNER, &row.id)
                .await
                .unwrap()
                .active_turn
                .is_none()
        );
        let mut start = engine::TurnStart::from(&engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: vec![],
            agent_id: None,
            conversation_id: Some(row.id.clone()),
            text: "a separate task".into(),
            model: None,
            access_mode: None,
        });
        start.execution_enrollment = true;
        start.owner_instruction_source = Some(engine::OwnerInstructionSource::FirstPartyOwner);
        engine::begin_turn(&h.state.db, OWNER, start, &h.state.encryption_keys)
            .await
            .unwrap();
        if successor_retained {
            h.state
                .db
                .collection::<bson::Document>(
                    crate::models::assistant_conversation::COLLECTION_NAME,
                )
                .update_one(
                    doc! {"_id": &row.id},
                    doc! {"$set": {"active_turn.execution_permission_resume": true}},
                )
                .await
                .unwrap();
        }
        let next = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
        let next_turn = turn_of(&next);
        let next_watch = watch(&h, &next, &next_turn).await;
        let next_job = job(&h, &next, &next_turn).await;
        let next_artifact = uuid::Uuid::new_v4().to_string();
        h.state.db.collection::<bson::Document>(ARTIFACTS).insert_one(doc! {
            "_id": &next_artifact,"user_id":OWNER,"conversation_id":&row.id,"turn_id":&next_turn,"state":"pending",
            "watch_id":&next_watch,"source_result_identity":"b".repeat(64),"artifact_index":0_i64
        }).await.unwrap();
        let events = vec![
            doc! {"id": &old_watch,"kind":crate::services::async_service_operation::EVENT_KIND,
            "text":"old result", "created_at":bson::DateTime::now()},
            doc! {"id": &next_watch,"kind":crate::services::async_service_operation::EVENT_KIND,
            "text":"successor result", "created_at":bson::DateTime::now()},
        ];
        h.state
            .db
            .collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&row.id},
                doc! {"$set":{"pending_events":bson::to_bson(&events).unwrap()}},
            )
            .await
            .unwrap();
        stop_bound_turn(&h.state, OWNER, &row.id, &turn)
            .await
            .unwrap();
        let current = h
            .state
            .db
            .collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
            .find_one(doc! {"_id":&row.id})
            .await
            .unwrap()
            .unwrap();
        let active = current.get_document("active_turn").unwrap();
        assert_eq!(active.get_str("turn_id").unwrap(), next_turn);
        assert!(!active.get_bool("stop_requested").unwrap());
        let pending = current.get_array("pending_events").unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(
            pending[0].as_document().unwrap().get_str("id").unwrap(),
            next_watch
        );
        assert_eq!(state_of(&h, WATCHES, &old_watch).await, "cancelled");
        assert_eq!(state_of(&h, JOBS, &old_job).await, "finished");
        assert_eq!(state_of(&h, ARTIFACTS, &old_artifact).await, "discarded");
        assert_eq!(state_of(&h, WATCHES, &next_watch).await, "waiting");
        assert_eq!(state_of(&h, JOBS, &next_job).await, "running");
        assert_eq!(state_of(&h, ARTIFACTS, &next_artifact).await, "pending");
        assert_eq!(run_of(&h, &row.id, &run).await.state, RunState::Cancelled);
        h.finish().await;
    }
}
