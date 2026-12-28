//! The pause owns observation only. It cannot start a turn or issue another submit.
use super::*;
use crate::services::guild::{JOB_CONTINUATION_READINESS, routing::digest};
use guild_client::contract::{common::Assignee, lifecycle::Status};
use std::collections::HashSet;

async fn ready(db: &Database) -> AppResult<()> {
    if !registration::capability_ready(db, JOB_CONTINUATION_READINESS).await? {
        return Err(AppError::SecurityReadinessUnavailable);
    }
    Ok(())
}

// Do not disable unrelated questions and approvals during a rolling upgrade.
pub(in crate::services::guild::worker) async fn require_support(
    db: &Database,
    row: &Run,
) -> AppResult<()> {
    if row.owner_kind.is_person()
        && (!row.service_jobs.is_empty()
            || db
                .collection::<Document>(WATCHES)
                .find_one(pending(row))
                .projection(doc! {"_id":1})
                .await?
                .is_some())
    {
        ready(db).await?;
    }
    Ok(())
}

pub(in crate::services::guild::worker) async fn checkpoint(
    db: &Database,
    row: &Run,
) -> AppResult<Vec<String>> {
    if !row.owner_kind.is_person() {
        return Ok(vec![]);
    }
    let mut ids = row.service_jobs.clone();
    let mut cursor = db
        .collection::<Document>(WATCHES)
        .find(pending(row))
        .projection(doc! {"api_key_id":1})
        .limit(operations::MAX_CONVERSATION as i64 + 1)
        .await?;
    let mut key: Option<String> = None;
    while let Some(w) = cursor.try_next().await? {
        if key.is_none() {
            key = Some(thread_key(db, row).await?);
        }
        if w.get_str("api_key_id").ok() == key.as_deref() {
            let id = w.get_str("_id").map_err(|_| invalid())?;
            if !ids.iter().any(|other| other == id) {
                ids.push(id.to_owned());
            }
        }
    }
    if ids.len() > operations::MAX_CONVERSATION as usize {
        return Err(invalid());
    }
    // Recording IDs after pauseRun and recovering old receipts must
    // finish even if fleet readiness changes. Poll and transfer gate use.
    Ok(ids)
}

pub(super) fn parked(w: &AsyncServiceOperation) -> Document {
    doc! {"_id":&w.workspace_run_id,"user_id":&w.user_id,"agent_id":&w.agent_id,
    "conversation_id":&w.conversation_id,"owner_kind":{"$ne":"organization"},
    "phase":"waiting","active":false,"reason":authorization::WAIT,"revoked":{"$ne":true},
    "service_jobs":&w.id,"restart_pause":{"$ne":true},"credit_wait":{"$ne":true},
    "$and":[{"$or":[{"question_id":{"$type":"string"}},{"card":{"$type":"string"}}]}]}
}

// An ordinary watch lease alone must never authorize a parked poll.
// Bind the live check to this sweep, including its subordinate CMA reads.
tokio::task_local! {
    static CHECKED_PAUSE: (String, String);
}

pub(super) fn checked(w: &AsyncServiceOperation) -> bool {
    CHECKED_PAUSE
        .try_with(|(watch, lease)| *watch == w.id && Some(lease) == w.lease_id.as_ref())
        .unwrap_or(false)
}

// A parked checkpoint has no heartbeat. Read as the original agent, without
// Acting-Run, before each observation. A reoffer can race this read. Defer
// that poll and let admission move it, without manufacturing an access loss.
pub(crate) async fn with_poll_access(
    state: &AppState,
    w: &AsyncServiceOperation,
    read: impl Future<Output = AppResult<()>>,
) -> AppResult<()> {
    let db = &state.db;
    let mut filter = parked(w);
    let Some(row) = jobs(db).find_one(filter.clone()).await? else {
        return read.await;
    };
    let lease = w.lease_id.clone().ok_or_else(invalid)?;
    ready(db).await?;
    let directory = Directory::connect(state).await.map_err(|_| invalid())?;
    if !matches!(
        remote::eligible(db, &row, &directory).await?,
        remote::Eligibility::Ready
    ) {
        return Err(invalid());
    }
    let pause = held(&row)?;
    let workspace = pause.workspace_id;
    let work = remote::agent(&row, &directory)?
        .get_work_item(&workspace, &row.item)
        .await
        .map_err(|e| {
            directory.rejected(&e);
            invalid()
        })?;
    if work.id.as_str() != row.item
        || work.workspace_id != workspace
        || work.root_id.as_str() != row.root
        || work.run_id.as_ref().is_some_and(|id| id != &pause.run_id)
        || work.fence.as_ref().is_some_and(|f| f != &pause.fence)
        || !matches!(&work.assignee,Some(Assignee::Agent(id)) if id.as_str()==row.remote_id)
        || row.originator_hash.as_ref() != Some(&digest(work.originator.as_str()))
        || work.status != Status::Waiting
        || !match &row.question_id {
            Some(id) => question::paused(&work, id),
            None => matches!(work.waiting_for, Some(WaitFor::Authorization { .. })),
        }
    {
        return Err(invalid());
    }
    if let Some(event) = &row.stop_check {
        filter.extend(doc! {"generation":row.generation,"stop_check":event});
        if jobs(db)
            .update_one(filter, doc! {"$unset":{"stop_check":1}})
            .await?
            .matched_count
            != 1
        {
            return Err(invalid());
        }
    }
    CHECKED_PAUSE.scope((w.id.clone(), lease), read).await
}

pub(in crate::services::guild::worker) async fn briefing(
    state: &AppState,
    db: &Database,
    row: &Run,
    work: &mut serde_json::Value,
) -> AppResult<Option<Vec<String>>> {
    if !row.owner_kind.is_person() || (row.resumed_question.is_none() && row.resumed_card.is_none())
    {
        return Ok(None);
    }
    let prior = jobs(db).find_one(doc!{"_id":&row.checkpoint,"phase":"waiting","reason":authorization::WAIT,
        "workspace_id":&row.workspace_id,"item":&row.item,"remote_id":&row.remote_id,"user_id":&row.user_id,
        "root":&row.root,"runtime_id":&row.runtime_id,"owner_kind":{"$ne":"organization"},
        "originator_hash":&row.originator_hash,"fence":{"$lt":row.fence},"active":false,
        "agent_id":&row.agent_id,"conversation_id":&row.conversation_id,"generation":row.generation,
        "revoked":{"$ne":true},"service_jobs.0":{"$exists":true}}).await?;
    let Some(prior) = prior else { return Ok(None) };
    ready(db).await?;
    // A recovered claim can outlive the membership check at acquisition.
    // Do not expose even open job references to an ineligible worker.
    let unavailable = || AppError::Internal("Workspace membership unavailable".into());
    let directory = Directory::connect(state).await.map_err(|_| unavailable())?;
    match remote::eligible(db, row, &directory)
        .await
        .map_err(|_| unavailable())?
    {
        remote::Eligibility::Ready => {}
        remote::Eligibility::Stopped => return Err(unavailable()),
        remote::Eligibility::Ineligible => {
            // Latch the ordinary release reason if the agent switched off after claim.
            remote::start_allowed(db, row, &directory).await?;
            return Err(invalid());
        }
    }
    Box::pin(recheck(state, db, &prior)).await?;
    let jobs = batch(db, &prior).await?;
    if !jobs.open.is_empty() {
        work["open_service_jobs"] = serde_json::Value::Array(jobs.open);
    }
    Ok(Some(jobs.results))
}

// A result can be ready for hours before the answer. Check the current
// service grant and contract before exposing even an operation reference.
// Keep a refusal on the original watch, fenced against a concurrent move.
pub(in crate::services::guild) async fn recheck(
    state: &AppState,
    db: &Database,
    prior: &Run,
) -> AppResult<()> {
    let mut filter = pending(prior);
    filter
        .extend(doc! {"_id":{"$in":&prior.service_jobs},"api_key_id":thread_key(db,prior).await?});
    let watches = db.collection::<AsyncServiceOperation>(WATCHES);
    let operations: Vec<_> = watches.find(filter.clone()).await?.try_collect().await?;
    let allowed = Box::pin(authorized(state, &prior.user_id, &operations)).await?;
    for w in operations {
        // A reservation can be awaiting its first send receipt. It has no
        // result yet. Only the submitting call can set its binding and ID.
        if w.state == "submitting"
            || (w.result_encrypted.is_none()
                && matches!(w.state.as_str(), "ready" | "queued")
                && w.reason.as_deref() != Some("completed"))
        {
            continue;
        }
        if allowed.contains(&w.id) {
            continue;
        }
        let mut exact = filter.clone();
        exact.insert("_id", &w.id);
        watches
            .update_one(
                exact,
                doc! {"$unset":{"secret_context_versions.result_encrypted":""},
                "$set":{"state":"ready","reason":"authority_lost","result_encrypted":null,
                "lease_id":null,"lease_until":null,"poll_at":DateTime::now()}},
            )
            .await?;
        notify(db, &w).await?;
    }
    Ok(())
}

// A result can finish after resumption or lose its grant after admission.
// Check the actual consuming turn, including later synthesis rounds, before
// quoting either the saved bytes or their provider identifiers.
pub(crate) async fn delivery_access(
    state: &AppState,
    thread: &AssistantConversation,
    operations: &[AsyncServiceOperation],
) -> AppResult<HashSet<String>> {
    let db = &state.db;
    let active = thread.active_turn.as_ref().ok_or_else(invalid)?;
    let marker = active.guild.as_ref().ok_or_else(invalid)?;
    let mut filter = turn::execution(marker, &thread.user_id, &thread.id, &active.turn_id);
    filter.insert("stop_check", bson::Bson::Null);
    let row = jobs(db).find_one(filter).await?.ok_or_else(invalid)?;
    let directory = Directory::connect(state).await.map_err(|_| invalid())?;
    if !row.owner_kind.is_person()
        || thread_key(db, &row).await? != thread.credential_api_key_id
        || !matches!(
            remote::eligible(db, &row, &directory).await?,
            remote::Eligibility::Ready
        )
    {
        return Err(invalid());
    }
    let allowed = Box::pin(authorized(state, &row.user_id, operations)).await?;
    turn::execution_share(db, thread, None).await?;
    Ok(allowed)
}

async fn authorized(
    state: &AppState,
    owner: &str,
    operations: &[AsyncServiceOperation],
) -> AppResult<HashSet<String>> {
    use crate::services::{assistant_service_execution as execution, mcp_service as mcp};
    let db = &state.db;
    let mut allowed = HashSet::new();
    let ids: Vec<_> = operations.iter().map(|w| w.service_id.clone()).collect();
    if ids.is_empty() {
        return Ok(allowed);
    }
    let catalog = Box::pin(mcp::load_authorization_catalog(
        db,
        &state.node_ws_manager,
        owner,
        mcp::ServiceScope::Allowed(&ids),
        &ids,
    ))
    .await?;
    for w in operations {
        let contract = catalog
            .services
            .iter()
            .find(|s| s.service_id == w.service_id)
            .and_then(|s| {
                let submit = s.endpoints.iter().find(|e| {
                    e.endpoint_id == w.submit_endpoint_id
                        && e.async_operation.as_ref() == Some(&w.contract)
                })?;
                execution::async_contract_binding(s, submit).ok()
            });
        if contract.is_some()
            && contract == w.contract_binding
            && match execution::checkpoint_binding_matches(db, w).await {
                Ok(ok) => ok,
                Err(
                    AppError::Forbidden(_)
                    | AppError::Unauthorized(_)
                    | AppError::NotFound(_)
                    | AppError::AssistantTurnRequired,
                ) => false,
                Err(e) => return Err(e),
            }
        {
            allowed.insert(w.id.clone());
        }
    }
    Ok(allowed)
}

// This runs inside the same transaction that consumed the checkpoint.
// A result that wins the race with the briefing must be staged again.
pub(in crate::services::guild::worker) async fn take_over(
    db: &Database,
    tx: &mut ClientSession,
    prior: &Run,
    row: &Run,
    thread: &AssistantConversation,
    turn: &str,
    results: Option<&[String]>,
) -> AppResult<Vec<String>> {
    if prior.service_jobs.is_empty() && results.is_none() {
        return Ok(vec![]);
    }
    let results = results.ok_or_else(invalid)?;
    if !prior.owner_kind.is_person()
        || !row.owner_kind.is_person()
        || prior.phase != "waiting"
        || prior.root != row.root
        || prior.originator_hash != row.originator_hash
        || prior.sequence >= row.sequence
        || prior.service_jobs.is_empty()
        || prior.service_jobs.len() > operations::MAX_CONVERSATION as usize
        || thread.guild_run_id.as_ref() != Some(&prior.id)
        || thread.credential_api_key_id.is_empty()
        || !thread.owns_agent(&row.agent_id)
        || thread.user_id != row.user_id
        || !thread.automation_thread
        || thread.active_turn.is_some()
        || thread.stopped_window.is_some()
        || thread.guest_turn
        || thread.group_id.is_some()
        || thread.channel.is_some()
        || thread.shared_agent_thread
        || thread.collaboration.is_some()
    {
        return Err(invalid());
    }
    ready(db).await?;
    let remaining = bind(db, tx, prior, thread, turn, results, &row.id).await?;
    let mut open = source(prior);
    open.insert("api_key_id", &thread.credential_api_key_id);
    let now = DateTime::now();
    open.extend(
        doc! {"_id":{"$in":&remaining},"state":{"$in":["submitting","waiting"]},
        "deadline":{"$gt":now},"expires_at":{"$gt":now},"workspace_result_turn":null},
    );
    let watches = db.collection::<Document>(WATCHES);
    if !remaining.is_empty()
        && watches
            .update_many(
                open,
                doc! {"$set":{"workspace_run_id":&row.id,
                "lease_id":null,"lease_until":null}},
            )
            .session(&mut *tx)
            .await?
            .matched_count
            != remaining.len() as u64
    {
        return Err(AppError::AssistantTurnActive);
    }
    Ok(remaining)
}
