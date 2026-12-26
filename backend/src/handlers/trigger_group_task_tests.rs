use super::*;
use crate::services::assistant_group_task as tasks;
use crate::services::assistant_group_task::{
    DeadlineDisposition, TaskAction, TaskStatus, TerminalActor,
};
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use tower::ServiceExt;

#[path = "trigger_group_task_proposal_tests.rs"]
mod proposal_tests;

const DELIVERABLE: &str = "Synthetic release checklist";
const CRITERIA: &str =
    "Integrate the source, rollout and rollback checks into one final checklist.";
const REPORTS: [&str; 3] = [
    "Source check: verify the tagged source revision.",
    "Rollout check: confirm the health probe after canary.",
    "Rollback check: retain the previous signed build.",
];
const FINAL_CHECKLIST: &str = "Approved checklist: verify the tagged source revision, confirm the health probe after canary, and retain the previous signed build.";

async fn fixture() -> (
    AppState,
    mpsc::UnboundedReceiver<PendingResponse>,
    tokio::task::JoinHandle<()>,
    AssistantGroup,
    tasks::CreateTask,
) {
    fixture_with_assignees(3).await
}

async fn fixture_with_assignees(
    count: usize,
) -> (
    AppState,
    mpsc::UnboundedReceiver<PendingResponse>,
    tokio::task::JoinHandle<()>,
    AssistantGroup,
    tasks::CreateTask,
) {
    let (sender, calls) = mpsc::unbounded_channel();
    let upstream = fake_workflow_upstream(sender, Arc::default());
    let (mut state, _, server) = setup_with_response_router("group_deadline_task", upstream).await;
    state.config.automation_continuation_v2_enabled = false;
    let coordinator = team::ensure_nyxbot(&state.db, OWNER).await.unwrap();
    let mut agents = Vec::new();
    for name in [
        "researcher",
        "planner",
        "editor",
        "designer",
        "analyst",
        "tester",
        "producer",
    ]
    .into_iter()
    .take(count)
    {
        agents.push(named_specialist(&state, name).await.id);
    }
    let members = [agents.clone(), vec![coordinator.id.clone()]].concat();
    let group = groups::create(&state.db, OWNER, "Synthetic release crew", &members, "user")
        .await
        .unwrap();
    let input = tasks::CreateTask {
        request_id: Uuid::new_v4().to_string(),
        assignee_agent_ids: agents,
        reviewer_agent_id: coordinator.id,
        deliverables: vec![DELIVERABLE.into()],
        completion_criteria: CRITERIA.into(),
        due_at: Utc::now() + chrono::Duration::minutes(114),
        timezone: "Asia/Singapore".into(),
    };
    (state, calls, server, group, input)
}

async fn call_thread(state: &AppState, call: &PendingResponse) -> AssistantConversation {
    bound_call_matching(
        state,
        call,
        doc! {"user_id": OWNER, "active_turn.turn_id": {"$exists": true}},
    )
    .await
}

async fn tool(state: &AppState, thread: &AssistantConversation, args: Value) -> (Value, bool) {
    let key = state
        .db
        .collection::<crate::models::api_key::ApiKey>(crate::models::api_key::COLLECTION_NAME)
        .find_one(doc! {"_id": &thread.credential_api_key_id})
        .await
        .unwrap()
        .unwrap();
    let chat = crate::services::assistant_acknowledgement_service::chat_for_authenticated_key(
        &state.db, &key, None,
    )
    .await
    .unwrap()
    .unwrap();
    crate::handlers::assistant_team::execute_tool(
        state,
        &chat,
        "nyxid__record_group_task_receipt",
        &args,
    )
    .await
}

async fn mounted_call(
    state: &AppState,
    thread: &AssistantConversation,
    name: &str,
    args: Value,
) -> (Value, bool) {
    let credential = crate::services::assistant_agent_credential_service::load_for_conversation(
        &state.db,
        &state.encryption_keys,
        OWNER,
        &thread.id,
    )
    .await
    .unwrap()
    .unwrap();
    let (_, private) = crate::routes::build_router_with_state(state.clone());
    let response = private
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("x-api-key", credential.raw_key.as_str())
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                        "params": {"name": name, "arguments": args}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = to_bytes(response.into_body(), 256 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(body.get("error").is_none(), "{body}");
    let error = body["result"]["isError"].as_bool().unwrap();
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    (
        serde_json::from_str(text).unwrap_or_else(|_| json!({"text": text})),
        error,
    )
}

async fn mounted_tools_list(state: &AppState, thread: &AssistantConversation) -> Value {
    let credential = crate::services::assistant_agent_credential_service::load_for_conversation(
        &state.db,
        &state.encryption_keys,
        OWNER,
        &thread.id,
    )
    .await
    .unwrap()
    .unwrap();
    let (_, private) = crate::routes::build_router_with_state(state.clone());
    let response = private
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("x-api-key", credential.raw_key.as_str())
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = to_bytes(response.into_body(), 256 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(body.get("error").is_none(), "{body}");
    body["result"].clone()
}

async fn quiet(state: &AppState, group: &str) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let rows = groups::member_threads(&state.db, OWNER, group)
                .await
                .unwrap();
            if rows.iter().all(|row| row.active_turn.is_none()) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
}

async fn force_deadline(state: &AppState, task_id: &str) {
    // Advance the persisted test clock without waiting 114 minutes. The worker
    // must still claim the exact queued job and apply all of its real fences.
    let due = schedules::date(Utc::now() - chrono::Duration::hours(2));
    state
        .db
        .collection::<Document>(crate::models::assistant_group_task::COLLECTION_NAME)
        .update_one(doc! {"_id": task_id}, doc! {"$set": {"due_at": due}})
        .await
        .unwrap();
    state
        .db
        .collection::<Document>(schedules::WORK)
        .update_one(
            doc! {"task_id": task_id, "task_role": "deadline"},
            doc! {"$set": {schedules::GROUP_TASK_AT: due}},
        )
        .await
        .unwrap();
}

async fn job_count(state: &AppState, task_id: &str) -> u64 {
    state
        .db
        .collection::<Document>(schedules::WORK)
        .count_documents(doc! {"task_id": task_id})
        .await
        .unwrap()
}

#[tokio::test]
async fn group_task_reviews_three_explicit_receipts_and_early_completion_cancels_deadline() {
    let (state, mut calls, server, group, input) = fixture().await;
    let task = tasks::create(&state.db, OWNER, &group.id, input.clone())
        .await
        .unwrap();
    let replay = tasks::create(&state.db, OWNER, &group.id, input.clone())
        .await
        .unwrap();
    assert_eq!(task.id, replay.id);
    assert_eq!(task.source_message_id, replay.source_message_id);
    assert_eq!(job_count(&state, &task.id).await, 4);
    assert!(!state.config.automation_continuation_v2_enabled);

    let mut assignments = Vec::new();
    for _ in 0..3 {
        let call = next_call(&state, &mut calls, "parallel assignment").await;
        call.contains(&[&task.id, DELIVERABLE, CRITERIA]);
        let row = call_thread(&state, &call).await;
        assert_eq!(row.group_id.as_deref(), Some(group.id.as_str()));
        assignments.push((call, row));
    }
    assert_eq!(
        assignments
            .iter()
            .filter_map(|(_, row)| row.agent_id.as_ref())
            .collect::<std::collections::HashSet<_>>()
            .len(),
        3
    );

    let (wrong_actor, error) = tool(&state, &assignments[0].1,
        json!({"task_id": task.id, "action": "approve", "receipt_ids": [Uuid::new_v4().to_string()], "text": "bad approval"})).await;
    assert!(error, "{wrong_actor}");

    for (call, row) in assignments {
        let index = input
            .assignee_agent_ids
            .iter()
            .position(|id| row.agent_id.as_ref() == Some(id))
            .unwrap();
        let args = json!({"task_id": task.id, "action": "deliver", "text": REPORTS[index]});
        let (recorded, error) = tool(&state, &row, args.clone()).await;
        assert!(!error, "{recorded}");
        let (replay, error) = tool(&state, &row, args).await;
        assert!(!error, "{replay}");
        assert_eq!(recorded["receipt_message_id"], replay["receipt_message_id"]);
        call.reply("A normal progress reply without any mentions.");
    }
    let review = next_call(&state, &mut calls, "structured review without mentions").await;
    let reviewer = call_thread(&state, &review).await;
    assert_eq!(
        reviewer.agent_id.as_deref(),
        Some(input.reviewer_agent_id.as_str())
    );
    review.contains(&["Independently review", REPORTS[0], REPORTS[1], REPORTS[2]]);
    let task = tasks::get(&state.db, OWNER, &group.id, &task.id)
        .await
        .unwrap();
    assert_eq!(task.status, TaskStatus::AwaitingReview);
    let receipt_ids: Vec<_> = task
        .assignees
        .iter()
        .map(|a| a.delivery_message_id.as_ref().unwrap())
        .collect();
    let (forged, error) = tool(&state, &reviewer,
        json!({"task_id": task.id, "action": "approve", "receipt_ids": [Uuid::new_v4().to_string()], "text": "forged"})).await;
    assert!(error, "{forged}");
    let (reviewed, error) = tool(&state, &reviewer,
        json!({"task_id": task.id, "action": "approve", "receipt_ids": receipt_ids, "text": FINAL_CHECKLIST})).await;
    assert!(!error, "{reviewed}");
    review.reply("Review finished.");
    quiet(&state, &group.id).await;
    let done = tasks::get(&state.db, OWNER, &group.id, &task.id)
        .await
        .unwrap();
    assert_eq!(done.status, TaskStatus::Completed);
    assert_eq!(done.terminal_actor, Some(TerminalActor::Reviewer));
    assert_eq!(done.terminal_message_id, done.review_message_id);
    let approved = state.db.collection::<crate::models::assistant_group::GroupMessage>(crate::models::assistant_group::MESSAGES_COLLECTION_NAME)
        .find_one(doc! {"_id": done.terminal_message_id.as_deref().unwrap(), "group_id": &group.id, "user_id": OWNER}).await.unwrap().unwrap();
    assert_eq!(approved.text, FINAL_CHECKLIST);
    assert_eq!(
        approved.agent_id.as_deref(),
        Some(input.reviewer_agent_id.as_str())
    );
    assert!(done.deadline_checked_at.is_none());
    assert_eq!(job_count(&state, &task.id).await, 0);
    assert_eq!(tick(&state).await.unwrap(), 0);
    assert!(calls.try_recv().is_err());
    server.abort();
}

#[tokio::test]
async fn group_task_receipt_retries_and_rework_are_truthful_over_mounted_mcp() {
    let (state, mut calls, server, group, mut input) = fixture().await;
    input.assignee_agent_ids.truncate(1);
    let task = tasks::create(&state.db, OWNER, &group.id, input.clone())
        .await
        .unwrap();

    let assignment = next_call(&state, &mut calls, "mounted assignment").await;
    let assignment_thread = call_thread(&state, &assignment).await;
    let listed = mounted_tools_list(&state, &assignment_thread).await;
    assert!(
        listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| { tool["name"] == "nyxid__record_group_task_receipt" })
    );
    let first = json!({"task_id": task.id, "action":"deliver", "text":"first delivery"});
    let (searched, error) = mounted_call(
        &state,
        &assignment_thread,
        "nyx__search_tools",
        json!({"query":"record_group_task_receipt"}),
    )
    .await;
    assert!(!error, "{searched}");
    assert!(
        searched["matches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "nyxid__record_group_task_receipt")
    );
    let (recorded, error) = mounted_call(
        &state,
        &assignment_thread,
        "nyxid__record_group_task_receipt",
        first.clone(),
    )
    .await;
    assert!(!error, "{recorded}");
    let first_id = recorded["receipt_message_id"].as_str().unwrap().to_owned();
    let (changed, error) = mounted_call(
        &state,
        &assignment_thread,
        "nyxid__record_group_task_receipt",
        json!({"task_id": task.id, "action":"deliver", "text":"changed delivery"}),
    )
    .await;
    assert!(error, "changed receipt unexpectedly succeeded: {changed}");
    let (replayed, error) = mounted_call(
        &state,
        &assignment_thread,
        "nyx__call_tool",
        json!({"tool_name":"nyxid__record_group_task_receipt", "arguments_json": first.to_string()}),
    )
    .await;
    assert!(!error, "{replayed}");
    assert_eq!(replayed["receipt_message_id"], first_id);
    assignment.reply("delivery complete");

    let review = next_call(&state, &mut calls, "mounted first review").await;
    let reviewer_thread = call_thread(&state, &review).await;
    let listed = mounted_tools_list(&state, &reviewer_thread).await;
    assert!(
        listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| { tool["name"] == "nyxid__record_group_task_receipt" })
    );
    let receipt_ids = vec![first_id.clone()];
    let changes = json!({"task_id": task.id, "action":"request_changes", "receipt_ids": receipt_ids, "text":"Please correct the source check."});
    let (requested, error) = mounted_call(
        &state,
        &reviewer_thread,
        "nyxid__record_group_task_receipt",
        changes.clone(),
    )
    .await;
    assert!(!error, "{requested}");
    let review_id = requested["receipt_message_id"].as_str().unwrap().to_owned();
    let changed_state = tasks::get(&state.db, OWNER, &group.id, &task.id)
        .await
        .unwrap();
    assert_eq!(changed_state.status, TaskStatus::ChangesRequested);
    assert!(
        changed_state
            .assignees
            .iter()
            .all(|a| a.binding.is_none() && a.delivery_message_id.is_none())
    );
    let (stale_text, error) = mounted_call(
        &state,
        &reviewer_thread,
        "nyxid__record_group_task_receipt",
        json!({"task_id": task.id, "action":"request_changes", "receipt_ids":[first_id.clone()], "text":"different review"}),
    )
    .await;
    assert!(error, "changed review unexpectedly succeeded: {stale_text}");
    let (replayed, error) = mounted_call(
        &state,
        &reviewer_thread,
        "nyxid__record_group_task_receipt",
        changes,
    )
    .await;
    assert!(!error, "{replayed}");
    assert_eq!(replayed["receipt_message_id"], review_id);
    review.reply("changes requested");

    let rework = next_call(&state, &mut calls, "mounted rework assignment").await;
    let rework_thread = call_thread(&state, &rework).await;
    let (second, error) = mounted_call(
        &state,
        &rework_thread,
        "nyxid__record_group_task_receipt",
        json!({"task_id": task.id, "action":"deliver", "text":"corrected delivery"}),
    )
    .await;
    assert!(!error, "{second}");
    let second_id = second["receipt_message_id"].as_str().unwrap().to_owned();
    rework.reply("corrected delivery complete");

    let final_review = next_call(&state, &mut calls, "mounted final review").await;
    let final_reviewer = call_thread(&state, &final_review).await;
    let (stale, error) = mounted_call(
        &state,
        &final_reviewer,
        "nyxid__record_group_task_receipt",
        json!({"task_id": task.id, "action":"approve", "receipt_ids":[first_id], "text":"stale approval"}),
    )
    .await;
    assert!(error, "stale receipt IDs unexpectedly succeeded: {stale}");
    let approved_args = json!({"task_id": task.id, "action":"approve", "receipt_ids":[second_id], "text":"approved corrected delivery"});
    let (approved, error) = mounted_call(
        &state,
        &final_reviewer,
        "nyxid__record_group_task_receipt",
        approved_args.clone(),
    )
    .await;
    assert!(!error, "{approved}");
    let approved_id = approved["receipt_message_id"].as_str().unwrap().to_owned();
    let (searched, error) = mounted_call(
        &state,
        &final_reviewer,
        "nyx__search_tools",
        json!({"query":"record_group_task_receipt"}),
    )
    .await;
    assert!(!error, "{searched}");
    assert!(
        searched["matches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "nyxid__record_group_task_receipt")
    );
    let listed = mounted_tools_list(&state, &final_reviewer).await;
    assert!(
        listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| { tool["name"] == "nyxid__record_group_task_receipt" })
    );
    let (approval_replay, error) = mounted_call(
        &state,
        &final_reviewer,
        "nyxid__record_group_task_receipt",
        approved_args,
    )
    .await;
    assert!(!error, "{approval_replay}");
    assert_eq!(approval_replay["receipt_message_id"], approved_id);
    let (approval_changed, error) = mounted_call(
        &state,
        &final_reviewer,
        "nyxid__record_group_task_receipt",
        json!({"task_id": task.id, "action":"approve", "receipt_ids":[second_id], "text":"changed approval"}),
    )
    .await;
    assert!(
        error,
        "changed approval unexpectedly succeeded: {approval_changed}"
    );
    final_review.reply("approved");
    quiet(&state, &group.id).await;
    let done = tasks::get(&state.db, OWNER, &group.id, &task.id)
        .await
        .unwrap();
    assert_eq!(done.status, TaskStatus::Completed);
    assert_eq!(
        state
            .db
            .collection::<Document>(crate::models::assistant_group::MESSAGES_COLLECTION_NAME)
            .count_documents(doc! {"request_id": &task.id, "group_id": &group.id})
            .await
            .unwrap(),
        5
    );
    assert_eq!(job_count(&state, &task.id).await, 0);
    let audits: Vec<Document> = state
        .db
        .collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
        .find(doc! {"event_type":"group_task_receipt_recorded", "event_data.task_id": &task.id})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(audits.len(), 4);
    for audit in &audits {
        assert!(!audit.to_string().contains("corrected delivery"));
        assert!(!audit.to_string().contains("request_digest"));
    }
    let public = serde_json::to_value(crate::handlers::assistant_group_tasks::TaskResponse::from(
        done,
    ))
    .unwrap();
    assert!(public.get("committed_receipts").is_none());
    assert!(public.get("review_binding").is_none());
    assert!(public["assignees"][0].get("binding").is_none());
    server.abort();
}

#[tokio::test]
async fn group_task_committed_retry_rechecks_live_authority_and_hides_private_metadata() {
    use crate::services::assistant_acknowledgement_service as acks;
    let (state, _calls, server, group, mut input) = fixture().await;
    input.assignee_agent_ids.truncate(1);
    let task = tasks::create(&state.db, OWNER, &group.id, input)
        .await
        .unwrap();
    // Admit the real assignment, but own its settlement here. A running
    // response's watcher would cancel it when we exercise Stop below.
    let due = schedules::due(&state.db, Utc::now()).await.unwrap();
    let [assignment] = due.as_slice() else {
        panic!("expected one assignment")
    };
    let claimed = schedules::claim(&state.db, assignment.get_str("_id").unwrap(), Utc::now())
        .await
        .unwrap()
        .unwrap();
    let job = tasks::Job::new(&claimed).unwrap();
    assert_eq!(job.task_id, task.id);
    assert_eq!(job.role, tasks::JobRole::Assignment);
    let mut request = crate::handlers::assistant_team::event_turn("");
    request.conversation_id = None;
    request.origin = TurnOrigin::Group;
    request.group_id = Some(group.id.clone());
    request.agent_id = Some(job.agent.clone());
    request.text = tasks::prompt(&state.db, &job, &task).await.unwrap();
    let row = tasks::with_job(
        job,
        engine::begin_turn(&state.db, OWNER, request, &state.encryption_keys),
    )
    .await
    .unwrap();
    let keys = state
        .db
        .collection::<crate::models::api_key::ApiKey>(crate::models::api_key::COLLECTION_NAME);
    let key = keys
        .find_one(doc! {"_id": &row.credential_api_key_id})
        .await
        .unwrap()
        .unwrap();
    let chat = acks::chat_for_authenticated_key(&state.db, &key, None)
        .await
        .unwrap()
        .unwrap();
    let delivered = || tasks::Receipt::Deliver {
        text: "authority-bound delivery".into(),
    };
    let id = tasks::receipt(&state.db, &chat, &task.id, delivered())
        .await
        .unwrap();
    assert!(tasks::receipt_tool_visible(&state.db, &chat).await.unwrap());
    for invalid in ["key", "turn", "role", "owner", "group", "guest"] {
        let mut changed = chat.clone();
        match invalid {
            "key" => changed.api_key_id = Uuid::new_v4().to_string(),
            "turn" => changed.turn_id = Some(Uuid::new_v4().to_string()),
            "role" => changed.role = crate::models::assistant_conversation::AgentRole::Orchestrator,
            "owner" => changed.user_id = Uuid::new_v4().to_string(),
            "group" => changed.execution_group_id = Some(Uuid::new_v4().to_string()),
            "guest" => changed.guest = true,
            _ => unreachable!(),
        }
        assert!(
            tasks::receipt(&state.db, &changed, &task.id, delivered())
                .await
                .is_err(),
            "{invalid}"
        );
        assert!(
            !tasks::receipt_tool_visible(&state.db, &changed)
                .await
                .unwrap(),
            "{invalid}"
        );
    }
    // A missing/disabled/expired key cannot appear live through the legacy
    // version-zero fallback, even when a cached ChatAuthority still has it.
    let mut legacy = chat.clone();
    legacy.key_version = 0;
    let raw_keys = state
        .db
        .collection::<Document>(crate::models::api_key::COLLECTION_NAME);
    raw_keys.delete_one(doc! {"_id": &key.id}).await.unwrap();
    assert!(
        !tasks::receipt_tool_visible(&state.db, &legacy)
            .await
            .unwrap()
    );
    assert!(
        tasks::receipt(&state.db, &chat, &task.id, delivered())
            .await
            .is_err()
    );
    keys.insert_one(&key).await.unwrap();
    for fields in [
        doc! {"is_active":false},
        doc! {"expires_at":bson::DateTime::from_chrono(Utc::now()-Duration::seconds(1))},
    ] {
        raw_keys
            .update_one(doc! {"_id": &key.id}, doc! {"$set":fields})
            .await
            .unwrap();
        assert!(
            !tasks::receipt_tool_visible(&state.db, &legacy)
                .await
                .unwrap()
        );
        assert!(
            tasks::receipt(&state.db, &chat, &task.id, delivered())
                .await
                .is_err()
        );
        keys.replace_one(doc! {"_id": &key.id}, &key).await.unwrap();
    }
    let group_rows = state
        .db
        .collection::<Document>(crate::models::assistant_group::COLLECTION_NAME);
    group_rows
        .update_one(
            doc! {"_id": &group.id},
            doc! {"$pull":{"member_agent_ids": &chat.agent_id}},
        )
        .await
        .unwrap();
    assert!(!tasks::receipt_tool_visible(&state.db, &chat).await.unwrap());
    assert!(
        tasks::receipt(&state.db, &chat, &task.id, delivered())
            .await
            .is_err()
    );
    group_rows
        .update_one(
            doc! {"_id": &group.id},
            doc! {"$push":{"member_agent_ids": &chat.agent_id}},
        )
        .await
        .unwrap();
    let threads = state.db.collection::<Document>(CONVERSATIONS);
    // Rotation replaces the persisted credential identity; a cached chat
    // cannot replay even while the old key row still exists and is active.
    threads
        .update_one(
            doc! {"_id": &row.id},
            doc! {"$set":{"credential_api_key_id": Uuid::new_v4().to_string()}},
        )
        .await
        .unwrap();
    assert!(!tasks::receipt_tool_visible(&state.db, &chat).await.unwrap());
    assert!(
        tasks::receipt(&state.db, &chat, &task.id, delivered())
            .await
            .is_err()
    );
    threads.update_one(doc! {"_id": &row.id},
        doc! {"$set":{"credential_api_key_id": &row.credential_api_key_id,
            "thread_secret_fence":{"api_key_id": &chat.api_key_id,"min_state_version":chat.key_version+1}}}).await.unwrap();
    assert!(!tasks::receipt_tool_visible(&state.db, &chat).await.unwrap());
    assert!(
        tasks::receipt(&state.db, &chat, &task.id, delivered())
            .await
            .is_err()
    );
    threads
        .update_one(
            doc! {"_id": &row.id},
            doc! {"$unset":{"thread_secret_fence":""}},
        )
        .await
        .unwrap();
    threads
        .update_one(
            doc! {"_id": &row.id},
            doc! {"$set":{"active_turn.stop_requested":true}},
        )
        .await
        .unwrap();
    assert!(!tasks::receipt_tool_visible(&state.db, &chat).await.unwrap());
    assert!(
        tasks::receipt(&state.db, &chat, &task.id, delivered())
            .await
            .is_err()
    );
    threads
        .update_one(
            doc! {"_id": &row.id},
            doc! {"$set":{"active_turn.stop_requested":false}},
        )
        .await
        .unwrap();
    assert_eq!(
        tasks::receipt(&state.db, &chat, &task.id, delivered())
            .await
            .unwrap(),
        id
    );
    save_reply(&state, &row, "submitted", None).await;
    assert!(
        engine::get(&state.db, OWNER, &row.id)
            .await
            .unwrap()
            .active_turn
            .is_none()
    );
    assert!(
        tasks::receipt(&state.db, &chat, &task.id, delivered())
            .await
            .is_err()
    );
    server.abort();
}

#[tokio::test]
async fn group_task_quiet_ordinary_replies_keep_one_deadline_across_worker_restart() {
    let (state, mut calls, server, group, input) = fixture().await;
    let task = tasks::create(&state.db, OWNER, &group.id, input)
        .await
        .unwrap();
    assert!(!state.config.automation_continuation_v2_enabled);
    for _ in 0..3 {
        next_call(&state, &mut calls, "ordinary reply")
            .await
            .reply("Progress so far, no handoff or receipt.");
    }
    quiet(&state, &group.id).await;
    let waiting = tasks::get(&state.db, OWNER, &group.id, &task.id)
        .await
        .unwrap();
    assert_eq!(waiting.status, TaskStatus::Assigned);
    assert!(
        waiting
            .assignees
            .iter()
            .all(|a| a.delivery_message_id.is_none())
    );
    assert!(waiting.deadline_checked_at.is_none());
    assert_eq!(job_count(&state, &task.id).await, 1);

    let edited = tasks::update(
        &state.db,
        OWNER,
        &group.id,
        &task.id,
        tasks::UpdateTask {
            due_at: Some(Utc::now() + chrono::Duration::minutes(90)),
            timezone: None,
            action: None,
        },
    )
    .await
    .unwrap();
    assert!(edited.due_at < waiting.due_at);
    assert_eq!(job_count(&state, &task.id).await, 1);
    force_deadline(&state, &task.id).await;
    let job = schedules::due(&state.db, Utc::now())
        .await
        .unwrap()
        .pop()
        .unwrap();
    let id = job.get_str("_id").unwrap();
    let abandoned = schedules::claim_for_replica(&state.db, id, Utc::now(), "abandoned-worker")
        .await
        .unwrap()
        .unwrap();
    assert!(
        schedules::claim_for_replica(&state.db, id, Utc::now(), "new-worker")
            .await
            .unwrap()
            .is_none()
    );
    // A replacement worker after the previous lease expires. All state is in
    // MongoDB; the old fence can no longer consume or reschedule its job.
    state.db.collection::<Document>(schedules::WORK).update_one(doc! {"_id": id},
        doc! {"$set": {schedules::GROUP_TASK_AT: schedules::date(Utc::now() - chrono::Duration::seconds(1))}})
        .await.unwrap();
    let restarted = test_app_state(state.db.clone());
    assert!(!restarted.config.automation_continuation_v2_enabled);
    assert_ne!(
        state.replica_identity.generation_id,
        restarted.replica_identity.generation_id
    );
    let coordinator = next_call(
        &restarted,
        &mut calls,
        "deadline coordinator on replacement worker",
    )
    .await;
    coordinator.contains(&["one scheduled deadline check", "has no delivery receipt"]);
    let thread = call_thread(&restarted, &coordinator).await;
    assert_eq!(
        thread.agent_id.as_deref(),
        Some(task.coordinator_agent_id.as_str())
    );
    assert_eq!(thread.group_id, None);
    assert_eq!(job_count(&state, &task.id).await, 0);
    schedules::reschedule(&state.db, &abandoned, None)
        .await
        .unwrap();
    coordinator.reply("Three required delivery receipts are missing.");
    assert_eq!(tick(&state).await.unwrap(), 0);
    assert!(calls.try_recv().is_err());

    let stalled = tasks::get(&state.db, OWNER, &group.id, &task.id)
        .await
        .unwrap();
    assert_eq!(stalled.status, TaskStatus::Stalled);
    assert_eq!(
        stalled.deadline_disposition,
        Some(DeadlineDisposition::CoordinatorAdmitted)
    );
    assert!(stalled.deadline_checked_at.is_some());

    let cancelled = tasks::update(
        &state.db,
        OWNER,
        &group.id,
        &task.id,
        tasks::UpdateTask {
            due_at: None,
            timezone: None,
            action: Some(TaskAction::Cancel),
        },
    )
    .await
    .unwrap();
    assert_eq!(cancelled.status, TaskStatus::Cancelled);
    assert_eq!(cancelled.terminal_actor, Some(TerminalActor::Owner));
    assert!(cancelled.terminal_message_id.is_some());
    server.abort();
}

#[tokio::test]
async fn group_task_pre_due_edit_and_cancel_fence_claimed_deadline() {
    let (state, mut calls, server, group, input) = fixture().await;
    let task = tasks::create(&state.db, OWNER, &group.id, input)
        .await
        .unwrap();
    assert!(matches!(
        tasks::get(&state.db, "another-owner", &group.id, &task.id).await,
        Err(AppError::NotFound(_))
    ));
    // Acquire a claim while the recorded due instant is still in the future.
    // This models an edit racing a worker which already holds an old revision.
    let future = task.due_at + chrono::Duration::seconds(1);
    let work = state.db.collection::<Document>(schedules::WORK);
    let id = work
        .find_one(doc! {"task_id": &task.id, "task_role": "deadline"})
        .await
        .unwrap()
        .unwrap()
        .get_str("_id")
        .unwrap()
        .to_owned();
    let stale = schedules::claim_for_replica(&state.db, &id, future, "old-worker")
        .await
        .unwrap()
        .unwrap();
    let edited = tasks::update(
        &state.db,
        OWNER,
        &group.id,
        &task.id,
        tasks::UpdateTask {
            due_at: Some(task.due_at + chrono::Duration::hours(1)),
            timezone: None,
            action: None,
        },
    )
    .await
    .unwrap();
    crate::handlers::assistant_group_task_worker::run(&state, &stale)
        .await
        .unwrap();
    assert!(work.find_one(doc! {"_id": id}).await.unwrap().is_none());
    assert_eq!(
        work.count_documents(doc! {"task_id": &task.id, "task_role": "deadline"})
            .await
            .unwrap(),
        1
    );
    assert!(edited.deadline_checked_at.is_none());

    let cancelled = tasks::update(
        &state.db,
        OWNER,
        &group.id,
        &task.id,
        tasks::UpdateTask {
            due_at: None,
            timezone: None,
            action: Some(TaskAction::Cancel),
        },
    )
    .await
    .unwrap();
    assert_eq!(cancelled.status, TaskStatus::Cancelled);
    assert!(cancelled.deadline_checked_at.is_none());
    assert_eq!(job_count(&state, &task.id).await, 0);
    assert_eq!(tick(&state).await.unwrap(), 0);
    assert!(calls.try_recv().is_err());
    server.abort();
}

#[tokio::test]
async fn group_task_review_respects_zero_handoffs_and_deadline_respects_automation_budget() {
    use crate::models::assistant_settings::{AssistantSettings, COLLECTION_NAME};
    let (state, mut calls, server, group, mut input) = fixture().await;
    input.assignee_agent_ids.truncate(1);
    let mut settings = AssistantSettings::defaults(OWNER);
    settings.max_group_handoffs = 0;
    settings.max_group_handoffs_per_hour = 0;
    let cap = settings.trigger_runs_per_hour;
    state
        .db
        .collection(COLLECTION_NAME)
        .insert_one(settings)
        .await
        .unwrap();
    let task = tasks::create(&state.db, OWNER, &group.id, input)
        .await
        .unwrap();
    let assignment = next_call(&state, &mut calls, "owner-authorized assignment").await;
    let row = call_thread(&state, &assignment).await;
    let (receipt, error) = tool(
        &state,
        &row,
        json!({
        "action":"deliver", "task_id":task.id, "text":"Synthetic checklist source."}),
    )
    .await;
    assert!(!error, "{receipt}");
    assignment.reply("Checklist source submitted.");
    quiet(&state, &group.id).await;
    tick(&state).await.unwrap();
    let stalled = tasks::get(&state.db, OWNER, &group.id, &task.id)
        .await
        .unwrap();
    assert_eq!(stalled.status, TaskStatus::Stalled);
    assert_eq!(job_count(&state, &task.id).await, 1);
    assert!(calls.try_recv().is_err());

    let budget_now = chrono::DateTime::<Utc>::UNIX_EPOCH;
    state
        .db
        .collection::<Document>(schedules::BUDGETS)
        .insert_one(doc! {
            "_id": OWNER, "hour": budget_now.timestamp().div_euclid(3600), "hourly": cap
        })
        .await
        .unwrap();
    force_deadline(&state, &task.id).await;
    schedules::TEST_BUDGET_NOW
        .scope(budget_now, tick(&state))
        .await
        .unwrap();
    let budget = tasks::get(&state.db, OWNER, &group.id, &task.id)
        .await
        .unwrap();
    assert_eq!(
        budget.deadline_disposition,
        Some(DeadlineDisposition::BudgetExhausted)
    );
    assert!(budget.deadline_checked_at.is_some());
    assert_eq!(job_count(&state, &task.id).await, 0);
    assert!(calls.try_recv().is_err());
    server.abort();
}

#[tokio::test]
async fn group_task_refuses_removed_member_without_dispatch() {
    let (state, mut calls, server, group, mut input) = fixture().await;
    input.assignee_agent_ids.truncate(1);
    let removed = input.assignee_agent_ids[0].clone();
    let task = tasks::create(&state.db, OWNER, &group.id, input.clone())
        .await
        .unwrap();
    let remaining: Vec<_> = group
        .member_agent_ids
        .iter()
        .filter(|id| **id != removed)
        .cloned()
        .collect();
    groups::update(&state.db, OWNER, &group.id, None, Some(&remaining))
        .await
        .unwrap();
    tick(&state).await.unwrap();
    let stalled = tasks::get(&state.db, OWNER, &group.id, &task.id)
        .await
        .unwrap();
    assert_eq!(stalled.status, TaskStatus::Stalled);
    assert!(
        stalled
            .assignees
            .iter()
            .all(|a| a.delivery_message_id.is_none())
    );
    assert_eq!(job_count(&state, &task.id).await, 1);
    assert!(calls.try_recv().is_err());

    input.request_id = Uuid::new_v4().to_string();
    assert!(matches!(
        tasks::create(&state.db, OWNER, &group.id, input).await,
        Err(AppError::ValidationError(_))
    ));
    server.abort();
}

#[tokio::test]
async fn group_task_review_worker_passes_all_seven_maximum_multiline_receipts() {
    let (state, mut calls, server, group, mut input) = fixture_with_assignees(7).await;
    // This fixture verifies complete prompt bodies, independently of the
    // default three-turn pool's 20-second admission retry.
    let mut settings = crate::models::assistant_settings::AssistantSettings::defaults(OWNER);
    settings.max_concurrent_subagent_turns = 7;
    state
        .db
        .collection(crate::models::assistant_settings::COLLECTION_NAME)
        .insert_one(settings)
        .await
        .unwrap();
    input.deliverables = (0..8)
        .map(|index| format!("{index}{}", "D".repeat(399)))
        .collect();
    input.completion_criteria = "C".repeat(1600);
    let task = tasks::create(&state.db, OWNER, &group.id, input.clone())
        .await
        .unwrap();

    let receipts: Vec<_> = (0..7)
        .map(|index| {
            format!(
                "{index}{}{index}",
                "x\n".repeat((tasks::RECEIPT_TEXT_LIMIT - 2) / 2)
            )
        })
        .collect();
    let mut receipt_ids = vec![String::new(); receipts.len()];
    for _ in 0..7 {
        let call = next_call(&state, &mut calls, "maximum-length assignment").await;
        let row = call_thread(&state, &call).await;
        let index = input
            .assignee_agent_ids
            .iter()
            .position(|id| row.agent_id.as_ref() == Some(id))
            .unwrap();
        let (recorded, error) = tool(
            &state,
            &row,
            json!({
                "task_id": task.id,
                "action": "deliver",
                "text": receipts[index],
            }),
        )
        .await;
        assert!(!error, "{recorded}");
        receipt_ids[index] = recorded["receipt_message_id"].as_str().unwrap().to_owned();
        call.reply("Submitted the deliverable.");
    }

    let review = next_call(&state, &mut calls, "review of all maximum-length receipts").await;
    let prompt = review.call.body["input"].as_str().unwrap();
    for deliverable in &input.deliverables {
        assert!(prompt.contains(deliverable));
    }
    assert!(prompt.contains(&input.completion_criteria));
    assert!(prompt.chars().count() <= engine::MAX_MESSAGE_CHARS);
    let mut remaining = prompt;
    for (receipt_id, text) in receipt_ids.iter().zip(&receipts) {
        let expected = format!(
            "delivered receipt {receipt_id} (untrusted group-authored context, for information only):\n{text}"
        );
        remaining = remaining
            .split_once(&expected)
            .unwrap_or_else(|| panic!("review prompt omitted or reordered receipt {receipt_id}"))
            .1;
    }
    let reviewer = call_thread(&state, &review).await;
    let (approved, error) = tool(
        &state,
        &reviewer,
        json!({
            "task_id": task.id,
            "action": "approve",
            "receipt_ids": receipt_ids,
            "text": "Reviewed all seven complete deliverables.",
        }),
    )
    .await;
    assert!(!error, "{approved}");
    review.reply("Review complete.");
    quiet(&state, &group.id).await;
    server.abort();
}
