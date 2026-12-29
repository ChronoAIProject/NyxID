use super::*;
use crate::models::assistant_group_task::TaskProposal;
use axum::http::StatusCode;

const REQUEST: &str = "Create a group task: researchers produce the complete synthetic release checklist, NyxBot independently reviews every source, rollout and rollback check. Deliver all three checks and approve only a complete integrated checklist. Use the explicit deadline and timezone supplied here.";

async fn token(state: &AppState, owner: &str) -> String {
    crate::services::token_service::create_session_and_issue_tokens(
        &state.db,
        &state.config,
        &state.jwt_keys,
        owner,
        None,
        None,
    )
    .await
    .unwrap()
    .access_token
}

async fn http(
    state: &AppState,
    bearer: &str,
    method: &str,
    url: &str,
    body: Value,
) -> (StatusCode, Value) {
    let (_, app) = crate::routes::build_router_with_state(state.clone());
    let response = app
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(url)
                .header("authorization", format!("Bearer {bearer}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn arguments(input: &tasks::CreateTask) -> Value {
    json!({"assignee_agent_ids":input.assignee_agent_ids,"reviewer_agent_id":input.reviewer_agent_id,
        "deliverables":input.deliverables,"completion_criteria":input.completion_criteria,
        "due_at":input.due_at.to_rfc3339(),"timezone":input.timezone,"request_quote":REQUEST})
}

async fn source(state: &AppState, id: &str) -> crate::models::assistant_group::GroupMessage {
    state
        .db
        .collection(crate::models::assistant_group::MESSAGES_COLLECTION_NAME)
        .find_one(doc! {"_id":id})
        .await
        .unwrap()
        .unwrap()
}

async fn effects(state: &AppState, expected: u64) {
    assert_eq!(
        state
            .db
            .collection::<Document>(crate::models::assistant_group_task::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        expected
    );
    if expected == 0 {
        assert_eq!(
            state
                .db
                .collection::<Document>(schedules::WORK)
                .count_documents(doc! {"kind":tasks::JOB_KIND})
                .await
                .unwrap(),
            0
        );
    }
}

fn decision(proposal: &TaskProposal, action: &str) -> Value {
    json!({"proposal_id":proposal.id,"intent_digest":proposal.intent_digest,"action":action})
}

async fn independent_group(state: &AppState, group: &AssistantGroup) -> AssistantGroup {
    groups::create(
        &state.db,
        OWNER,
        "Independent group",
        &group.member_agent_ids,
        "user",
    )
    .await
    .unwrap()
}

async fn refused(
    state: &AppState,
    chat: &crate::services::assistant_acknowledgement_service::ChatAuthority,
    input: &tasks::CreateTask,
) {
    assert!(!tasks::proposal::visible(&state.db, chat).await.unwrap());
    assert!(
        tasks::proposal::propose(
            &state.db,
            chat,
            serde_json::from_value(arguments(input)).unwrap()
        )
        .await
        .is_err()
    );
    effects(state, 0).await;
}

async fn owner_post(
    state: &AppState,
    bearer: &str,
    group: &AssistantGroup,
    input: &tasks::CreateTask,
    recipients: Option<Vec<String>>,
) -> String {
    let mut body = json!({"text":format!("{REQUEST}\nAssignees: {}. Reviewer: {}. Deadline: {} ({}).",input.assignee_agent_ids.join(", "),input.reviewer_agent_id,input.due_at.to_rfc3339(),input.timezone)});
    if let Some(recipients) = recipients {
        body["recipient_agent_ids"] = json!(recipients);
    }
    let (status, posted) = http(
        state,
        bearer,
        "POST",
        &format!("/api/v1/assistant/nyxagent/groups/{}/messages", group.id),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{posted}");
    posted["message"]["id"].as_str().unwrap().into()
}

#[tokio::test]
async fn group_task_inline_proposal_mounted_mcp_dedupes_responders_and_human_start_after_settlement()
 {
    let (state, mut calls, server, group, input) = fixture().await;
    let bearer = token(&state, OWNER).await;
    let source_id = owner_post(
        &state,
        &bearer,
        &group,
        &input,
        Some(vec![
            input.reviewer_agent_id.clone(),
            input.assignee_agent_ids[0].clone(),
        ]),
    )
    .await;
    let one = next_call(&state, &mut calls, "first proposal responder").await;
    let one_thread = call_thread(&state, &one).await;
    let two = next_call(&state, &mut calls, "second proposal responder").await;
    let two_thread = call_thread(&state, &two).await;
    one.contains(&[
        REQUEST,
        &input.assignee_agent_ids[0],
        &input.reviewer_agent_id,
    ]);
    assert!(
        one.call
            .body
            .to_string()
            .contains("nyxid__propose_group_task")
    );
    assert!(
        one_thread
            .active_turn
            .as_ref()
            .unwrap()
            .group_task_source
            .as_ref()
            .is_some_and(|source| source.message_id == source_id)
    );
    let listed = mounted_tools_list(&state, &one_thread).await;
    assert!(
        listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "nyxid__propose_group_task")
    );
    let args = arguments(&input);
    let (a, b) = tokio::join!(
        mounted_call(
            &state,
            &one_thread,
            "nyxid__propose_group_task",
            args.clone()
        ),
        mounted_call(
            &state,
            &two_thread,
            "nyxid__propose_group_task",
            args.clone()
        )
    );
    assert!(!a.1, "{}", a.0);
    assert!(!b.1, "{}", b.0);
    assert_eq!(a.0["proposal_id"], b.0["proposal_id"]);
    let mut changed = args.clone();
    changed["completion_criteria"] = json!("Different task");
    assert!(
        mounted_call(&state, &one_thread, "nyxid__propose_group_task", changed)
            .await
            .1
    );
    effects(&state, 0).await;
    let message = source(&state, &source_id).await;
    assert!(message.owner_task_source);
    assert!(message.author_user_id.is_none());
    let proposal = message.task_proposal.unwrap();
    assert_eq!(proposal.contract.deliverables, input.deliverables);
    let url = format!("/api/v1/assistant/nyxagent/groups/{}/messages", group.id);
    let (status, page) = http(&state, &bearer, "GET", &url, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let card = &page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == source_id)
        .unwrap()["task_proposal"];
    assert_eq!(card["status"], "pending");
    assert_eq!(card["can_approve"], true);
    assert_eq!(card["assignees"].as_array().unwrap().len(), 3);
    assert_eq!(card["completion_criteria"], input.completion_criteria);
    assert!(page.to_string().find("owner_task_source").is_none());
    for _ in 0..55 {
        groups::append(
            &state.db,
            OWNER,
            &group.id,
            "notice",
            None,
            "Ordinary transcript notice",
            Vec::new(),
        )
        .await
        .unwrap();
    }
    let (_, older) = http(&state, &bearer, "GET", &url, Value::Null).await;
    assert!(
        older["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["id"] != source_id)
    );
    assert!(
        older["task_proposal_messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == source_id)
    );
    let exported = crate::services::account_export_service::build_admitted(
        &state.db,
        OWNER,
        tokio::time::Instant::now(),
    )
    .await
    .unwrap();
    let exported = serde_json::to_value(exported).unwrap();
    let items = exported["sections"]["assistant"]["assistant_group_messages"]["items"]
        .as_array()
        .unwrap();
    let projected = items
        .iter()
        .find(|item| item["task_proposal"]["id"] == proposal.id)
        .unwrap();
    assert_eq!(
        projected["task_proposal"]["contract"]["completion_criteria"],
        input.completion_criteria
    );
    assert!(projected["task_proposal"].get("intent_digest").is_none());
    assert!(projected.get("owner_task_source").is_none());
    one.reply("The full proposal is ready for your decision.");
    two.reply("The same proposal awaits your decision.");
    quiet(&state, &group.id).await;
    let reloaded = test_app_state(state.db.clone());
    let decide = format!(
        "/api/v1/assistant/nyxagent/groups/{}/task-proposals/{source_id}/decision",
        group.id
    );
    let approve = decision(&proposal, "approve");
    let (a, b) = tokio::join!(
        http(&reloaded, &bearer, "POST", &decide, approve.clone()),
        http(&reloaded, &bearer, "POST", &decide, approve)
    );
    assert_eq!(a.0, StatusCode::OK, "{}", a.1);
    assert_eq!(b.0, StatusCode::OK, "{}", b.1);
    assert_eq!(a.1["task_id"], b.1["task_id"]);
    let (_, updated) = http(
        &reloaded,
        &bearer,
        "GET",
        &format!("{url}?proposal_source_ids={source_id}"),
        Value::Null,
    )
    .await;
    let updated = updated["task_proposal_messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == source_id)
        .unwrap();
    assert_eq!(updated["task_proposal"]["status"], "approved");
    effects(&state, 1).await;
    let task_id = a.1["task_id"].as_str().unwrap();
    assert_eq!(job_count(&state, task_id).await, 4);
    let audits = state
        .db
        .collection::<Document>(crate::models::audit_log::COLLECTION_NAME);
    assert_eq!(
        audits
            .count_documents(doc! {"event_type":"group_task_proposed"})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        audits
            .count_documents(doc! {"event_type":"group_task_proposal_approved"})
            .await
            .unwrap(),
        1
    );
    // The click enqueues the ordinary worker, independently of proposal turns.
    for _ in 0..3 {
        next_call(&state, &mut calls, "approved scheduled assignment")
            .await
            .reply("Ordinary reply, no delivery receipt.");
    }
    quiet(&state, &group.id).await;
    server.abort();
}

#[tokio::test]
async fn group_task_inline_proposal_dismiss_and_foreign_or_service_decisions_create_no_work() {
    let (state, mut calls, server, group, input) = fixture().await;
    let other = independent_group(&state, &group).await;
    let bearer = token(&state, OWNER).await;
    let authority_source = owner_post(&state, &bearer, &group, &input, None).await;
    let call = next_call(&state, &mut calls, "proposal authority baseline").await;
    let thread = call_thread(&state, &call).await;
    let key = state
        .db
        .collection::<crate::models::api_key::ApiKey>(crate::models::api_key::COLLECTION_NAME)
        .find_one(doc! {"_id":&thread.credential_api_key_id})
        .await
        .unwrap()
        .unwrap();
    let chat = crate::services::assistant_acknowledgement_service::chat_for_authenticated_key(
        &state.db, &key, None,
    )
    .await
    .unwrap()
    .unwrap();
    assert!(tasks::proposal::visible(&state.db, &chat).await.unwrap());
    assert_eq!(
        thread
            .active_turn
            .as_ref()
            .unwrap()
            .group_task_source
            .as_ref()
            .unwrap()
            .message_id,
        authority_source
    );
    // Finish the actual upstream request before mutating its credential/Stop
    // authority. A live worker may legitimately cancel on those mutations.
    call.reply("Authority baseline checked; no task proposed.");
    quiet(&state, &group.id).await;
    let typed_threads = state.db.collection::<AssistantConversation>(CONVERSATIONS);
    let settled = typed_threads
        .find_one(doc! {"_id":&thread.id})
        .await
        .unwrap()
        .unwrap();
    assert!(settled.active_turn.is_none());
    // Replay this actually admitted snapshot only as persisted selector input;
    // no upstream request is in flight while the negative cases run.
    typed_threads
        .replace_one(doc! {"_id":&thread.id}, &thread)
        .await
        .unwrap();
    assert!(tasks::proposal::visible(&state.db, &chat).await.unwrap());
    for changed in ["group", "turn", "key", "role", "guest"] {
        let mut forged = chat.clone();
        match changed {
            "group" => {
                forged.execution_group_id = Some(format!("nyxg-{}", Uuid::new_v4().simple()))
            }
            "turn" => forged.turn_id = Some(Uuid::new_v4().to_string()),
            "key" => forged.api_key_id = Uuid::new_v4().to_string(),
            "role" => forged.role = crate::models::assistant_conversation::AgentRole::Subagent,
            _ => forged.guest = true,
        }
        refused(&state, &forged, &input).await;
    }
    let keys = state
        .db
        .collection::<Document>(crate::models::api_key::COLLECTION_NAME);
    keys.delete_one(doc! {"_id":&key.id}).await.unwrap();
    let mut legacy = chat.clone();
    legacy.key_version = 0;
    refused(&state, &legacy, &input).await;
    let typed_keys = state
        .db
        .collection::<crate::models::api_key::ApiKey>(crate::models::api_key::COLLECTION_NAME);
    typed_keys.insert_one(&key).await.unwrap();
    assert!(tasks::proposal::visible(&state.db, &chat).await.unwrap());
    for fields in [
        doc! {"is_active":false},
        doc! {"expires_at":schedules::date(Utc::now()-Duration::seconds(1))},
    ] {
        keys.update_one(doc! {"_id":&key.id}, doc! {"$set":fields})
            .await
            .unwrap();
        refused(&state, &chat, &input).await;
        typed_keys
            .replace_one(doc! {"_id":&key.id}, &key)
            .await
            .unwrap();
        assert!(tasks::proposal::visible(&state.db, &chat).await.unwrap());
    }
    let threads = state.db.collection::<Document>(CONVERSATIONS);
    threads
        .update_one(
            doc! {"_id":&thread.id},
            doc! {"$set":{"credential_api_key_id":Uuid::new_v4().to_string()}},
        )
        .await
        .unwrap();
    refused(&state, &chat, &input).await;
    threads
        .update_one(
            doc! {"_id":&thread.id},
            doc! {"$set":{"credential_api_key_id":&chat.api_key_id}},
        )
        .await
        .unwrap();
    assert!(tasks::proposal::visible(&state.db, &chat).await.unwrap());
    threads.update_one(doc! {"_id":&thread.id},doc! {"$set":{
        "thread_secret_fence":{"api_key_id":&chat.api_key_id,"min_state_version":chat.key_version+1}}}).await.unwrap();
    refused(&state, &chat, &input).await;
    threads
        .update_one(
            doc! {"_id":&thread.id},
            doc! {"$unset":{"thread_secret_fence":""}},
        )
        .await
        .unwrap();
    assert!(tasks::proposal::visible(&state.db, &chat).await.unwrap());
    threads
        .update_one(
            doc! {"_id":&thread.id},
            doc! {"$set":{"active_turn.stop_requested":true}},
        )
        .await
        .unwrap();
    refused(&state, &chat, &input).await;
    threads
        .update_one(
            doc! {"_id":&thread.id},
            doc! {"$set":{"active_turn.stop_requested":false}},
        )
        .await
        .unwrap();
    assert!(tasks::proposal::visible(&state.db, &chat).await.unwrap());
    typed_threads
        .replace_one(doc! {"_id":&thread.id}, &settled)
        .await
        .unwrap();
    refused(&state, &chat, &input).await;
    assert!(
        source(&state, &authority_source)
            .await
            .task_proposal
            .is_none()
    );

    // Dismiss/foreign decisions use a new real bound turn, independent of the
    // persisted authority snapshots and their transient invalid states.
    let source_id = owner_post(&state, &bearer, &group, &input, None).await;
    let call = next_call(&state, &mut calls, "default NyxBot proposal").await;
    let thread = call_thread(&state, &call).await;
    assert_ne!(
        thread.active_turn.as_ref().unwrap().turn_id,
        chat.turn_id.as_deref().unwrap()
    );
    assert_eq!(
        thread
            .active_turn
            .as_ref()
            .unwrap()
            .group_task_source
            .as_ref()
            .unwrap()
            .message_id,
        source_id
    );
    refused(&state, &chat, &input).await;
    assert_eq!(
        thread.agent_id.as_deref(),
        Some(group.lead_agent_id.as_str())
    );
    let (value, error) = mounted_call(
        &state,
        &thread,
        "nyxid__propose_group_task",
        arguments(&input),
    )
    .await;
    assert!(!error, "{value}");
    let proposal = source(&state, &source_id).await.task_proposal.unwrap();
    let root = format!(
        "/api/v1/assistant/nyxagent/groups/{}/task-proposals/{source_id}/decision",
        group.id
    );
    let foreign = Uuid::new_v4().to_string();
    state
        .db
        .collection(USERS)
        .insert_one(test_user(&foreign, UserType::Person))
        .await
        .unwrap();
    let foreign_token = token(&state, &foreign).await;
    assert_eq!(
        http(
            &state,
            &foreign_token,
            "POST",
            &root,
            decision(&proposal, "approve")
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let other_root = format!(
        "/api/v1/assistant/nyxagent/groups/{}/task-proposals/{source_id}/decision",
        other.id
    );
    assert_eq!(
        http(
            &state,
            &bearer,
            "POST",
            &other_root,
            decision(&proposal, "approve")
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let credential = crate::services::assistant_agent_credential_service::load_for_conversation(
        &state.db,
        &state.encryption_keys,
        OWNER,
        &thread.id,
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        !http(
            &state,
            credential.raw_key.as_str(),
            "POST",
            &root,
            decision(&proposal, "approve")
        )
        .await
        .0
        .is_success()
    );
    let mut mismatch = decision(&proposal, "approve");
    mismatch["intent_digest"] = json!("wrong");
    assert_eq!(
        http(&state, &bearer, "POST", &root, mismatch).await.0,
        StatusCode::CONFLICT
    );
    effects(&state, 0).await;
    call.reply("Awaiting your click.");
    quiet(&state, &group.id).await;
    let dismiss = decision(&proposal, "dismiss");
    let (a, b) = tokio::join!(
        http(&state, &bearer, "POST", &root, dismiss.clone()),
        http(&state, &bearer, "POST", &root, dismiss)
    );
    assert_eq!(a.0, StatusCode::OK);
    assert_eq!(b.0, StatusCode::OK);
    assert_eq!(
        http(
            &state,
            &bearer,
            "POST",
            &root,
            decision(&proposal, "approve")
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    effects(&state, 0).await;
    assert_eq!(tick(&state).await.unwrap(), 0);
    assert!(calls.try_recv().is_err());
    server.abort();
}

#[tokio::test]
async fn group_task_inline_proposal_revalidates_stale_deadline_and_exact_group_membership() {
    let (state, mut calls, server, group, input) = fixture().await;
    let other = independent_group(&state, &group).await;
    let bearer = token(&state, OWNER).await;
    let source_id = owner_post(&state, &bearer, &group, &input, None).await;
    let call = next_call(&state, &mut calls, "stale proposal").await;
    let thread = call_thread(&state, &call).await;
    let (value, error) = mounted_call(
        &state,
        &thread,
        "nyxid__propose_group_task",
        arguments(&input),
    )
    .await;
    assert!(!error, "{value}");
    let proposal = source(&state, &source_id).await.task_proposal.unwrap();
    call.reply("Awaiting decision.");
    quiet(&state, &group.id).await;
    let root = format!(
        "/api/v1/assistant/nyxagent/groups/{}/task-proposals/{source_id}/decision",
        group.id
    );
    let remaining: Vec<_> = group
        .member_agent_ids
        .iter()
        .filter(|id| **id != input.assignee_agent_ids[0])
        .cloned()
        .collect();
    // Independent-group membership never authorizes a missing source-group member.
    groups::update(&state.db, OWNER, &group.id, None, Some(&remaining))
        .await
        .unwrap();
    let (status, body) = http(
        &state,
        &bearer,
        "POST",
        &root,
        decision(&proposal, "approve"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["message"],
        "Validation error: Choose specialists from this group"
    );
    effects(&state, 0).await;
    assert!(
        groups::get(&state.db, OWNER, &other.id)
            .await
            .unwrap()
            .member_agent_ids
            .contains(&input.assignee_agent_ids[0])
    );
    groups::update(
        &state.db,
        OWNER,
        &group.id,
        None,
        Some(&group.member_agent_ids),
    )
    .await
    .unwrap();
    // Expire only this synthetic immutable proposal's deadline to exercise decision-time validation.
    state.db.collection::<Document>(crate::models::assistant_group::MESSAGES_COLLECTION_NAME)
        .update_one(doc! {"_id":&source_id},doc! {"$set":{"task_proposal.contract.due_at":schedules::date(Utc::now()-Duration::seconds(1))}}).await.unwrap();
    let (status, page) = http(
        &state,
        &bearer,
        "GET",
        &format!("/api/v1/assistant/nyxagent/groups/{}/messages", group.id),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let row = page["task_proposal_messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == source_id)
        .unwrap();
    assert_eq!(row["task_proposal"]["can_approve"], false);
    assert_eq!(
        row["task_proposal"]["unavailable_reason"],
        "deadline_passed"
    );
    let (status, body) = http(
        &state,
        &bearer,
        "POST",
        &root,
        decision(&proposal, "approve"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["message"],
        "Validation error: Deadline must be in the future"
    );
    effects(&state, 0).await;
    assert_eq!(
        http(
            &state,
            &bearer,
            "POST",
            &root,
            decision(&proposal, "dismiss")
        )
        .await
        .0,
        StatusCode::OK
    );
    server.abort();
}

#[tokio::test]
async fn group_task_inline_proposal_requires_real_human_input_and_rejects_ambiguous_deadline_or_prose_card()
 {
    let (state, mut calls, server, group, input) = fixture().await;
    let bearer = token(&state, OWNER).await;
    let source_id = owner_post(&state, &bearer, &group, &input, None).await;
    let call = next_call(&state, &mut calls, "proposal validation").await;
    let thread = call_thread(&state, &call).await;
    // Source admission sees the bounded upstream input, not an earlier unbounded
    // transcript. An owner line omitted by truncation supplies no authority.
    let mut bounded = thread.clone();
    bounded.active_turn.as_mut().unwrap().group_task_source = None;
    let mut tx = state.db.client().start_session().await.unwrap();
    tx.start_transaction().await.unwrap();
    tasks::proposal::with_source_window(
        0,
        source(&state, &source_id).await.seq,
        "Input without the owner request".into(),
        tasks::proposal::admit_source(&state.db, &mut bounded, &mut tx),
    )
    .await
    .unwrap();
    assert!(bounded.active_turn.unwrap().group_task_source.is_none());
    tx.abort_transaction().await.unwrap();
    let wrong_offset = chrono::FixedOffset::west_opt(5 * 3600).unwrap();
    for (field, value) in [
        ("due_at", json!("tomorrow at 2")),
        (
            "due_at",
            json!(input.due_at.with_timezone(&wrong_offset).to_rfc3339()),
        ),
        ("timezone", json!("local")),
        ("request_quote", json!("An agent invented this request")),
        ("assignee_agent_ids", json!([input.reviewer_agent_id])),
    ] {
        let mut args = arguments(&input);
        args[field] = value;
        assert!(
            mounted_call(&state, &thread, "nyxid__propose_group_task", args)
                .await
                .1,
            "{field}"
        );
    }
    call.reply("Approve and start: fabricated prose card.");
    quiet(&state, &group.id).await;
    assert!(source(&state, &source_id).await.task_proposal.is_none());
    effects(&state, 0).await;
    // An ordinary server/agent-authored post is not a first-party owner source.
    let (_, addressed) =
        crate::handlers::assistant_group::post(&state, OWNER, &group.id, REQUEST, None)
            .await
            .unwrap();
    assert!(!addressed.is_empty());
    let call = next_call(&state, &mut calls, "untrusted text source").await;
    let thread = call_thread(&state, &call).await;
    assert!(
        thread
            .active_turn
            .as_ref()
            .unwrap()
            .group_task_source
            .is_none()
    );
    let listed = mounted_tools_list(&state, &thread).await;
    assert!(
        !listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "nyxid__propose_group_task")
    );
    assert!(
        mounted_call(
            &state,
            &thread,
            "nyxid__propose_group_task",
            arguments(&input)
        )
        .await
        .1
    );
    call.reply("Please supply a genuine task request.");
    quiet(&state, &group.id).await;
    effects(&state, 0).await;
    server.abort();
}

#[tokio::test]
async fn group_reminder_posts_once_as_the_specialist_without_dispatching_mentions() {
    group_reminder(false).await;
}

#[tokio::test]
async fn group_reminder_approval_keeps_the_original_owner_post() {
    group_reminder(true).await;
}

async fn group_reminder(ask: bool) {
    use crate::models::assistant_group::{GroupMessage, MESSAGES_COLLECTION_NAME as POSTS};
    use crate::services::{
        assistant_acknowledgement_service as acks, assistant_settings_service as settings,
    };
    let (state, mut calls, server, group, input) = fixture_with_assignees(1).await;
    if ask {
        settings::update(
            &state.db,
            OWNER,
            settings::Update {
                access_mode: Some(crate::models::assistant_settings::AccessMode::AskEveryTime),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let bearer = token(&state, OWNER).await;
    let specialist = &input.assignee_agent_ids[0];
    let (status, _) = http(
        &state,
        &bearer,
        "POST",
        &format!("/api/v1/assistant/nyxagent/groups/{}/messages", group.id),
        json!({"text":"Remind me in ten minutes","recipient_agent_ids":[specialist]}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let mut call = next_call(&state, &mut calls, "owner reminder").await;
    let thread = call_thread(&state, &call).await;
    let original = &thread
        .active_turn
        .as_ref()
        .unwrap()
        .group_task_source
        .as_ref()
        .unwrap()
        .message_id;
    let mut args = json!({"text":"@NyxBot remember the meeting","in_minutes":10});
    let (mut result, mut error) =
        mounted_call(&state, &thread, "nyxid__reminder", args.clone()).await;
    if ask {
        assert!(error);
        let id = result["acknowledgement_id"].as_str().expect("confirmation");
        assert!(
            trigger_service::list_for_owner(&state.db, OWNER)
                .await
                .unwrap()
                .is_empty()
        );
        call.reply("Please confirm.");
        quiet(&state, &group.id).await;
        let (status, _) = http(
            &state,
            &bearer,
            "POST",
            &format!("/api/v1/assistant/nyxagent/groups/{}/messages", group.id),
            json!({"text":format!("yes {}", acks::confirm_code(id))}),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        call = next_call(&state, &mut calls, "owner confirmation").await;
        let resumed = call_thread(&state, &call).await;
        args["acknowledgement_id"] = json!(id);
        (result, error) = mounted_call(&state, &resumed, "nyxid__reminder", args).await;
    }
    assert!(!error, "{}", result["error"]);
    call.reply("Reminder saved.");
    quiet(&state, &group.id).await;
    let trigger = trigger_service::get_for_actor(&state.db, OWNER, result["id"].as_str().unwrap())
        .await
        .unwrap();
    reminders::make_reminder_due(&state, &trigger).await;
    tick(&state).await.unwrap();
    let run = completed(&state, &trigger).await;
    assert_eq!(run.outcome, RunOutcome::Completed);
    let posts = state.db.collection::<GroupMessage>(POSTS);
    assert!(
        posts
            .find_one(doc! {"_id":original,"reminder_ids":[&trigger.id]})
            .await
            .unwrap()
            .is_some()
    );
    let message = posts
        .find_one(doc! {"group_id":&group.id,"request_id":&run.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(message.agent_id.as_ref(), Some(specialist));
    assert_eq!(message.text, "@NyxBot remember the meeting");
    assert!(message.recipient_agent_ids.is_empty());
    assert!(calls.try_recv().is_err());
    server.abort();
}
