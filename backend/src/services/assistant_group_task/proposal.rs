//! Personal-group task enrollment. A typed tool proposes; only the exact
//! first-party human decision creates scheduled work.
use super::*;
use crate::models::assistant_group_task::{
    ProposalContract, ProposalMember, ProposalSource, TaskProposal,
};
use crate::services::assistant_acknowledgement_service::ChatAuthority;

pub const TOOL: &str = "propose_group_task";

tokio::task_local! {
    static OWNER_POST: bool;
    static SOURCE_WINDOW: (i64, i64, String);
}

pub async fn owner_post<F: std::future::Future>(human: bool, future: F) -> F::Output {
    OWNER_POST.scope(human, future).await
}

pub fn is_owner_post() -> bool {
    OWNER_POST.try_with(|human| *human).unwrap_or(false)
}

pub async fn with_source_window<F: std::future::Future>(
    since: i64,
    newest: i64,
    input: String,
    future: F,
) -> F::Output {
    SOURCE_WINDOW.scope((since, newest, input), future).await
}

/// Capture only a genuine owner message actually included in this admitted
/// input. Handoffs, events, task workers and shared/org threads gain no source.
pub async fn admit_source(
    db: &Database,
    row: &mut AssistantConversation,
    tx: &mut ClientSession,
) -> AppResult<()> {
    let Ok((since, newest, input)) = SOURCE_WINDOW.try_with(Clone::clone) else {
        return Ok(());
    };
    let (Some(group), Some(agent), Some(turn)) = (&row.group_id, &row.agent_id, &row.active_turn)
    else {
        return Ok(());
    };
    if row.agent_owner_id.is_some()
        || row.shared_agent_thread
        || row.collaboration.is_some()
        || row.guest_turn
        || turn.origin != assistant_conversation::TurnOrigin::Group
        || turn.automation_work.is_some()
        || turn.trigger_run_id.is_some()
    {
        return Ok(());
    }
    let source = db
        .collection::<GroupMessage>(assistant_group::MESSAGES_COLLECTION_NAME)
        .find_one(
            doc! {"user_id": &row.user_id, "group_id": group, "role":"user",
            "owner_task_source":true, "collaboration":null, "org_group":{"$ne":true},
            "seq":{"$gt":since,"$lte":newest}, "recipient_agent_ids": agent},
        )
        .sort(doc! {"seq":-1})
        .session(tx)
        .await?;
    if let Some(source) = source {
        let rendered = format!(
            "\n[user]: {}",
            super::super::assistant_nyxagent::excerpt(&source.text, 3000).replace('\n', "\n    ")
        );
        if input.contains(&rendered) {
            row.active_turn.as_mut().unwrap().group_task_source = Some(ProposalSource {
                message_id: source.id,
                seq: source.seq,
            });
        }
    }
    Ok(())
}

fn unavailable() -> AppError {
    AppError::Forbidden("Only a live personal group agent answering the original owner message can propose this task".into())
}

async fn source_for(db: &Database, chat: &ChatAuthority) -> AppResult<Option<ProposalSource>> {
    let Some(group) = &chat.execution_group_id else {
        return Ok(None);
    };
    let Some(turn) = chat.turn_id.as_deref().filter(|_| {
        chat.turn_live && !chat.turn_stopped && !chat.guest && !chat.collaboration_thread
    }) else {
        return Ok(None);
    };
    if chat.org_agent_access.is_some() {
        return Ok(None);
    }
    let row = db
        .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
        .find_one(receipt_thread_filter(chat, group, turn, now_ms()))
        .await?;
    Ok(row.and_then(|row| row.active_turn.and_then(|turn| turn.group_task_source)))
}

pub async fn visible(db: &Database, chat: &ChatAuthority) -> AppResult<bool> {
    let Some(source) = source_for(db, chat).await? else {
        return Ok(false);
    };
    let Some(group_id) = &chat.execution_group_id else {
        return Ok(false);
    };
    let Some(group) = db
        .collection::<AssistantGroup>(assistant_group::COLLECTION_NAME)
        .find_one(
            doc! {"_id":group_id,"user_id":&chat.user_id,"member_agent_ids":&chat.agent_id,
            "collaboration":null,"created_by_user_id":null},
        )
        .await?
    else {
        return Ok(false);
    };
    if assistant_group_kind::classify(&group) != assistant_group_kind::GroupKind::Personal {
        return Ok(false);
    }
    if db
        .collection::<Document>(assistant_agent::COLLECTION_NAME)
        .find_one(
            doc! {"_id":&chat.agent_id,"user_id":&chat.user_id,"destroyed_at":null,
            "kind": if chat.is_orchestrator() {"nyxbot"} else {"specialist"}},
        )
        .projection(doc! {"_id":1})
        .await?
        .is_none()
    {
        return Ok(false);
    }
    if db
        .collection::<Document>(crate::models::api_key::COLLECTION_NAME)
        .find_one(
            doc! {"_id":&chat.api_key_id,"user_id":&chat.user_id,"is_active":true,
            "$or":[{"expires_at":null},{"expires_at":{"$gt":date(now_ms())}}]},
        )
        .projection(doc! {"_id":1})
        .await?
        .is_none()
    {
        return Ok(false);
    }
    Ok(db
        .collection::<Document>(assistant_group::MESSAGES_COLLECTION_NAME)
        .find_one(source_filter(&chat.user_id, group_id, &source))
        .projection(doc! {"_id":1})
        .await?
        .is_some())
}

fn source_filter(owner: &str, group: &str, source: &ProposalSource) -> Document {
    doc! {"_id":&source.message_id,"seq":source.seq,"user_id":owner,"group_id":group,
    "role":"user","owner_task_source":true,"org_group":{"$ne":true},"collaboration":null}
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Propose {
    pub assignee_agent_ids: Vec<String>,
    pub reviewer_agent_id: String,
    pub deliverables: Vec<String>,
    pub completion_criteria: String,
    /// RFC3339 includes an explicit offset; no ambiguous local clock input.
    pub due_at: String,
    pub timezone: String,
    /// Exact words in the bound owner message that request this task.
    pub request_quote: String,
}

fn request(id: &str, contract: &ProposalContract) -> CreateTask {
    CreateTask {
        request_id: id.into(),
        assignee_agent_ids: contract.assignee_agent_ids.clone(),
        reviewer_agent_id: contract.reviewer_agent_id.clone(),
        deliverables: contract.deliverables.clone(),
        completion_criteria: contract.completion_criteria.clone(),
        due_at: contract.due_at,
        timezone: contract.timezone.clone(),
    }
}

async fn named_members(
    db: &Database,
    group: &AssistantGroup,
    input: &CreateTask,
    tx: &mut ClientSession,
) -> AppResult<(Vec<ProposalMember>, ProposalMember)> {
    let mut assignees = Vec::new();
    let mut reviewer = None;
    for id in input
        .assignee_agent_ids
        .iter()
        .chain(std::iter::once(&input.reviewer_agent_id))
    {
        let agent = group_agent(db, group, id, tx).await?;
        if id != &input.reviewer_agent_id && agent.kind != AgentKind::Specialist {
            return Err(bad("Choose owned specialists for assignments"));
        }
        let member = ProposalMember {
            id: agent.id,
            name: agent
                .display_name
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(agent.name),
        };
        if id == &input.reviewer_agent_id {
            reviewer = Some(member);
        } else {
            assignees.push(member);
        }
    }
    Ok((assignees, reviewer.ok_or_else(unavailable)?))
}

pub async fn propose(
    db: &Database,
    chat: &ChatAuthority,
    input: Propose,
) -> AppResult<TaskProposal> {
    let source = source_for(db, chat).await?.ok_or_else(unavailable)?;
    let group_id = chat.execution_group_id.as_deref().ok_or_else(unavailable)?;
    let at = DateTime::parse_from_rfc3339(&input.due_at).map_err(|_| {
        bad("Use an absolute RFC3339 deadline with an explicit UTC offset and an IANA timezone")
    })?;
    valid_timezone(&input.timezone)?;
    let zone: chrono_tz::Tz = input
        .timezone
        .parse()
        .map_err(|_| bad("Use an IANA timezone"))?;
    // Explicit local offset must match the named zone. UTC is an unambiguous
    // absolute instant and can be displayed in any supplied zone.
    use chrono::Offset;
    if at.offset().local_minus_utc() != 0
        && at.offset().fix() != at.with_timezone(&zone).offset().fix()
    {
        return Err(bad(
            "The deadline offset does not match its timezone; clarify the intended time",
        ));
    }
    let contract = ProposalContract {
        assignee_agent_ids: input.assignee_agent_ids,
        reviewer_agent_id: input.reviewer_agent_id,
        deliverables: input.deliverables,
        completion_criteria: input.completion_criteria,
        due_at: date(at.with_timezone(&Utc)).to_chrono(),
        timezone: input.timezone,
    };
    let id = Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!(
            "nyxid:group-task-proposal:{}:{group_id}:{}",
            chat.user_id, source.message_id
        )
        .as_bytes(),
    )
    .to_string();
    let contract_input = request(&id, &contract);
    validate_contract(&contract_input)?;
    let digest = super::super::assistant_continuation::canonical_digest(
        &json!({"owner":chat.user_id,"group":group_id,"source":source.message_id,"contract":contract}),
    );
    let context = (
        db,
        chat,
        group_id,
        &source,
        &contract,
        &contract_input,
        &id,
        &digest,
        input.request_quote,
    );
    super::super::transaction_service::run_db_only(db, &context, |tx, &(db, chat, group_id, source, contract, input, id, digest, ref quote)| Box::pin(async move {
        let group = group_in_session(db, &chat.user_id, group_id, tx).await?;
        let agent = group_agent(db, &group, &chat.agent_id, tx).await?;
        if agent.is_nyxbot() != chat.is_orchestrator() { return Err(unavailable()); }
        let turn = chat.turn_id.as_deref().ok_or_else(unavailable)?;
        let live = db.collection::<Document>(assistant_conversation::COLLECTION_NAME)
            .update_one(receipt_thread_filter(chat, group_id, turn, now_ms()), doc! {"$inc":{"group_task_proposal_fence":1_i64}})
            .session(&mut *tx).await?;
        if live.matched_count != 1 { return Err(unavailable()); }
        let current = db.collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
            .find_one(doc! {"_id":&chat.conversation_id}).session(&mut *tx).await?.ok_or_else(unavailable)?;
        if current.active_turn.and_then(|turn| turn.group_task_source).is_none_or(|bound| bound.message_id != source.message_id || bound.seq != source.seq) {
            return Err(unavailable());
        }
        if db.collection::<Document>(crate::models::api_key::COLLECTION_NAME)
            .find_one(doc! {"_id":&chat.api_key_id,"user_id":&chat.user_id,"is_active":true,
                "$or":[{"expires_at":null},{"expires_at":{"$gt":date(now_ms())}}]})
            .session(&mut *tx).await?.is_none() { return Err(unavailable()); }
        let message = db.collection::<GroupMessage>(assistant_group::MESSAGES_COLLECTION_NAME)
            .find_one(source_filter(&chat.user_id, group_id, source)).session(&mut *tx).await?.ok_or_else(unavailable)?;
        if !valid_text(quote, 1600) || !super::super::assistant_nyxagent::excerpt(&message.text, 3000).contains(quote.as_str()) { return Err(bad("Quote the exact task request in the original owner message; ask for missing details in chat")); }
        if let Some(proposal) = message.task_proposal {
            if proposal.intent_digest != digest.as_str() { return Err(conflict("This owner message already has a different immutable task proposal")); }
            return Ok(proposal);
        }
        valid_deadline(contract.due_at)?;
        if db.collection::<Document>(assistant_group::MESSAGES_COLLECTION_NAME)
            .count_documents(doc! {"user_id":&chat.user_id,"group_id":group_id,"task_proposal.status":"pending"})
            .session(&mut *tx).await? >= MAX_OPEN { return Err(conflict("Dismiss an existing proposal before proposing another task")); }
        let (assignees, reviewer) = named_members(db, &group, input, tx).await?;
        super::super::erasure_admission::fence_in_session(db, &chat.user_id, tx).await?;
        let proposal = TaskProposal {id:(*id).clone(),intent_digest:(*digest).clone(),contract:(*contract).clone(),assignees,reviewer,
            status:"pending".into(),task_id:None,created_at:now_ms(),decided_at:None};
        db.collection::<Document>(assistant_group::MESSAGES_COLLECTION_NAME)
            .update_one(source_filter(&chat.user_id, group_id, source), doc! {"$set":{"task_proposal":bson::to_bson(&proposal).map_err(|_| unavailable())?}})
            .session(&mut *tx).await?;
        proposal_audit(db, &chat.user_id, group_id, source, &proposal, "group_task_proposed", tx).await?;
        Ok(proposal)
    })).await
}

/// Pinned proposal source rows refresh even after ordinary chat pushes their
/// original messages outside the newest transcript page. The pending cap is 12;
/// requested source IDs refresh only pending cards already loaded by the client.
pub async fn transcript_updates(
    db: &Database,
    owner: &str,
    group: &str,
    source_ids: &[String],
) -> AppResult<Vec<GroupMessage>> {
    use futures::TryStreamExt;
    let rows = db.collection::<GroupMessage>(assistant_group::MESSAGES_COLLECTION_NAME);
    let mut pending: Vec<GroupMessage> = rows.find(doc! {"user_id":owner,"group_id":group,"role":"user","owner_task_source":true,"task_proposal.status":"pending"})
        .sort(doc! {"seq":-1}).limit(MAX_OPEN as i64).await?.try_collect().await?;
    if !source_ids.is_empty() {
        let requested: Vec<GroupMessage> = rows.find(doc! {"_id":{"$in":source_ids},"user_id":owner,"group_id":group,"role":"user","owner_task_source":true,"task_proposal":{"$ne":null}})
            .limit(MAX_OPEN as i64).await?.try_collect().await?;
        pending.extend(requested);
    }
    Ok(pending)
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub proposal_id: String,
    pub intent_digest: String,
    pub action: DecisionAction,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionAction {
    Approve,
    Dismiss,
}

pub async fn decide(
    db: &Database,
    owner: &str,
    group_id: &str,
    message_id: &str,
    decision: Decision,
) -> AppResult<TaskProposal> {
    personal(super::super::assistant_group_service::get(db, owner, group_id).await?)?;
    let coordinator = if matches!(decision.action, DecisionAction::Approve) {
        Some(super::super::assistant_team_service::ensure_nyxbot(db, owner).await?)
    } else {
        None
    };
    let context = (db, owner, group_id, message_id, &decision, &coordinator);
    super::super::transaction_service::run_db_only(db, &context, |tx, &(db, owner, group_id, message_id, decision, coordinator)| Box::pin(async move {
        let group = group_in_session(db, owner, group_id, tx).await?;
        let message = db.collection::<GroupMessage>(assistant_group::MESSAGES_COLLECTION_NAME)
            .find_one(doc! {"_id":message_id,"user_id":owner,"group_id":group_id,"role":"user","owner_task_source":true,
                "collaboration":null,"org_group":{"$ne":true}}).session(&mut *tx).await?.ok_or_else(not_found)?;
        let mut proposal = message.task_proposal.ok_or_else(not_found)?;
        if proposal.id != decision.proposal_id || proposal.intent_digest != decision.intent_digest { return Err(conflict("This decision does not match the exact task proposal")); }
        let target = if matches!(decision.action, DecisionAction::Approve) {"approved"} else {"dismissed"};
        if proposal.status == target { return Ok(proposal); }
        if proposal.status != "pending" { return Err(conflict("This task proposal has already been decided")); }
        super::super::erasure_admission::fence_in_session(db, owner, tx).await?;
        if matches!(decision.action, DecisionAction::Approve) {
            let input = request(&proposal.id, &proposal.contract);
            validate_contract(&input)?;
            named_members(db, &group, &input, tx).await?;
            let task_id = Uuid::new_v5(&Uuid::parse_str(&proposal.id).map_err(|_| not_found())?,format!("group-task:{owner}:{group_id}").as_bytes()).to_string();
            let digest = super::super::assistant_continuation::canonical_digest(&json!(input));
            let task = create_in_session(db, owner, group_id, &task_id, &input, &digest, coordinator.as_ref().ok_or_else(unavailable)?, tx).await?;
            proposal.task_id = Some(task.id);
        }
        proposal.status = target.into();
        proposal.decided_at = Some(now_ms());
        db.collection::<Document>(assistant_group::MESSAGES_COLLECTION_NAME)
            .update_one(doc! {"_id":message_id,"user_id":owner,"group_id":group_id},doc! {"$set":{"task_proposal":bson::to_bson(&proposal).map_err(|_| unavailable())?}})
            .session(&mut *tx).await?;
        proposal_audit(db, owner, group_id, &ProposalSource {message_id:message_id.into(),seq:message.seq}, &proposal, if target=="approved" {"group_task_proposal_approved"} else {"group_task_proposal_dismissed"}, tx).await?;
        Ok(proposal)
    })).await
}

async fn proposal_audit(
    db: &Database,
    owner: &str,
    group: &str,
    source: &ProposalSource,
    proposal: &TaskProposal,
    event: &str,
    tx: &mut ClientSession,
) -> AppResult<()> {
    let key = super::super::audit_service::audit_chain_hmac_key().ok_or_else(unavailable)?;
    let actor = super::super::audit_service::AuditActor {
        user_id: owner.into(),
        ip_address: None,
        user_agent: None,
        api_key_id: None,
        api_key_name: None,
    };
    super::super::audit_service::log_actor_event_in_session(db,tx,key,&actor,event,
        json!({"group_id":group,"source_message_id":source.message_id,"proposal_id":proposal.id,"task_id":proposal.task_id,"status":proposal.status})).await
}
