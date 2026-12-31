//! A non-authorizing receipt survives the seven-day review. Keep only the
//! caller's refs and department names sealed, plus digests and returned IDs.
//! No key value, grant, conversation content or instructions are retained here.
use super::*;
use crate::services::assistant_links::AssistantPage;

pub(super) async fn new(
    state: &AppState,
    draft: &Proposal,
    plan: &Plan,
    lookup: &Document,
    body: &str,
) -> Result<Document> {
    let mut record = draft.clone();
    record.id = record.app_plan.take().ok_or(Error::Unavailable)?;
    record.proposal_id = format!("receipt-{}", draft.id);
    record.draft_expires_at = Some(draft.expires_at);
    record.expires_at =
        chrono::DateTime::from_timestamp(253402300799, 0).ok_or(Error::Unavailable)?;
    let payload = json!({
        "agents":plan.agents.iter().map(|a|&a.reference).collect::<Vec<_>>(),
        "departments":plan.departments.iter().map(|d|&d.name).collect::<Vec<_>>(),
    });
    store::bind_intent(&mut record, &payload);
    store::seal(state, &mut record, &payload).await?;
    let mut document = bson::to_document(&record).map_err(|_| Error::Unavailable)?;
    document.extend(lookup.clone());
    document.insert("plan_body", body);
    document.insert("plan_status", "waiting");
    Ok(document)
}

pub(super) async fn room(
    db: &Database,
    tx: &mut ClientSession,
    lookup: &Document,
) -> AppResult<bool> {
    let owner = lookup
        .get_str("user_id")
        .map_err(|_| AppError::AssistantTurnRequired)?;
    let client = lookup
        .get_str("plan_client")
        .map_err(|_| AppError::AssistantTurnRequired)?;
    room_for(db,tx,COLLECTION_NAME,
        doc! {"user_id":owner,"plan_client":{"$exists":true}},
        doc! {"user_id":owner,"plan_client":client,"plan_status":"waiting","draft_expires_at":{"$gt":bson::DateTime::now()}}
    ).await
}

pub(in crate::services::assistant_workspaces::setup) async fn room_for(
    db: &Database,
    tx: &mut ClientSession,
    collection: &str,
    mut recent: Document,
    pending: Document,
) -> AppResult<bool> {
    let rows = db.collection::<Document>(collection);
    let hour = bson::DateTime::from_chrono(Utc::now() - chrono::Duration::hours(1));
    recent.insert("created_at", doc! {"$gt":hour});
    let count = rows
        .count_documents(recent)
        .limit(10)
        .session(&mut *tx)
        .await?;
    if count >= 10 {
        return Ok(false);
    }
    let waiting = rows.count_documents(pending).limit(5).session(tx).await?;
    Ok(waiting < 5)
}

async fn update(
    db: &Database,
    tx: &mut ClientSession,
    head: &Proposal,
    status: &str,
    set: Document,
) -> AppResult<()> {
    let Some(id) = &head.app_plan else {
        return Ok(());
    };
    let filter = doc! {
        "user_id": &head.user_id, "_id": id,
        "proposal_id": format!("receipt-{}",head.id), "plan_status": status,
    };
    let saved = db
        .collection::<Document>(COLLECTION_NAME)
        .update_one(filter, doc! {"$set":set})
        .session(tx)
        .await?;
    if saved.matched_count != 1 {
        return Err(AppError::Conflict("Plan changed".into()));
    }
    Ok(())
}

pub(in crate::services::assistant_workspaces::setup) async fn decided(
    db: &Database,
    tx: &mut ClientSession,
    head: &Proposal,
    stopped: bool,
) -> AppResult<()> {
    update(
        db,
        tx,
        head,
        "waiting",
        doc! {"plan_status":if stopped {"stopped"} else {"creating"}},
    )
    .await
}

// Only creation receipts issued by the workspace service are public. In
// particular the local agent, consent, binding key and runtime stay private.
fn identifiers(run: &Creation) -> Document {
    if run
        .steps
        .iter()
        .any(|s| s.kind == "hire_ready" && (s.result.is_none() || run.stopped))
    {
        return Document::new();
    }
    let mut ids = doc! {"workspace":apply::result(run,"workspace",None)};
    for s in &run.steps {
        if let (Some(i), Some(id)) = (s.index, &s.result) {
            let kind = match s.kind.as_str() {
                "share" | "register" | "cma_registration" => "agent",
                "department" => "department",
                _ => continue,
            };
            ids.insert(format!("{kind}_{i}"), id);
        }
    }
    ids
}

pub(in crate::services::assistant_workspaces::setup) async fn finished(
    db: &Database,
    tx: &mut ClientSession,
    head: &Proposal,
    run: &Creation,
) -> AppResult<()> {
    if head.app_plan.is_none() {
        return Ok(());
    }
    update(
        db,
        tx,
        head,
        "creating",
        doc! {"plan_status":if run.stopped {"stopped"}else{"created"},"plan_ids":identifiers(run)},
    )
    .await
}

fn failure(run: &Creation, version: i64) -> (&'static str, bool) {
    let code = run
        .steps
        .iter()
        .filter(|s| s.result.is_none())
        .find_map(|s| s.reason.as_deref())
        .unwrap_or_default();
    match code {
        "changed" => (
            "A reviewed setting changed. Check the setup in the chat.",
            false,
        ),
        "unknown" => (
            "The outcome of a setup step is unknown. Check the workspace before continuing.",
            false,
        ),
        "prefix_taken" if version >= store::MAX_VERSIONS => (
            "The key prefix is in use and this plan has reached its revision limit. Prepare another plan.",
            false,
        ),
        "prefix_taken" => (
            "This key prefix is in use. Choose another in the chat.",
            true,
        ),
        "access" => (
            "Setup needs permission. Check access before resuming in the chat.",
            true,
        ),
        "conflict" => (
            "A workspace setting conflicts with this plan. Check it before resuming.",
            true,
        ),
        "cma_waiting" | "cma_paused" => (
            "A linked agent is waiting for the owner. Continue in the chat.",
            true,
        ),
        "limit" => (
            "A workspace limit was reached. Resume setup when there is room.",
            true,
        ),
        "" if apply::result(run, "workspace", None).is_some()
            && run
                .steps
                .iter()
                .any(|s| s.kind == "cma_permission" && s.result.is_none()) =>
        {
            (
                "The owner needs to give a linked agent permission in the chat.",
                true,
            )
        }
        other => (
            crate::services::guild::refusals::message(other)
                .unwrap_or("Setup paused. The owner can resume it in the chat."),
            true,
        ),
    }
}

pub(super) async fn response(state: &AppState, row: Document, body: Option<&str>) -> Result<Value> {
    if body.is_some_and(|hash| row.get_str("plan_body").ok() != Some(hash)) {
        return Err(Error::Conflict);
    }
    let receipt: Proposal = bson::from_document(row.clone()).map_err(|_| Error::Unavailable)?;
    let id = receipt
        .proposal_id
        .strip_prefix("receipt-")
        .ok_or(Error::Unavailable)?;
    let expires = receipt.draft_expires_at.ok_or(Error::Unavailable)?;
    let url = AssistantPage::Conversation {
        conversation: &receipt.conversation_id,
    }
    .url(&state.config.frontend_url);
    let mut status = row.get_str("plan_status").map_err(|_| Error::Unavailable)?;
    let mut ids = row.get_document("plan_ids").cloned().unwrap_or_default();
    let mut problem = None;
    if status == "waiting" {
        if expires <= Utc::now() {
            status = "expired";
        } else if state
            .db
            .collection::<Document>(COLLECTION_NAME)
            .find_one(
                doc! {"_id":id,"user_id":&receipt.user_id,"phase":"proposal",
                "app_plan":&receipt.id,"review_unavailable":true},
            )
            .projection(doc! {"_id":1})
            .await?
            .is_some()
        {
            status = "failed";
            problem = Some((
                "A selection is unavailable. The owner can reopen the chat to check again.",
                true,
            ));
        }
    }
    if status == "creating" {
        let head = state
            .db
            .collection::<Proposal>(COLLECTION_NAME)
            .find_one(
                doc! {"_id":id,"user_id":&receipt.user_id,"phase":"head","app_plan":&receipt.id},
            )
            .await?
            .ok_or(Error::Unavailable)?;
        let run = head.creation.as_ref().ok_or(Error::Unavailable)?;
        if run.complete || !run.steps.iter().any(|s| s.kind == "hire_ready") {
            ids = identifiers(run);
        }
        if run.stopped {
            status = "stopped";
        } else if run.complete {
            status = "created";
        } else if run.paused {
            status = "failed";
            problem = Some(failure(run, head.generation));
        }
    }
    let window_url = AssistantPage::WorkspacePlanReview { id }.url(&state.config.frontend_url);
    let mut reply =
        json!({"id":id,"url":url,"window_url":window_url,"status":status,"expires_at":expires});
    if status == "expired" {
        problem = Some(("The review deadline passed.", false));
    }
    if status == "stopped" {
        problem = Some((
            "The owner stopped setup or replaced this plan. This plan will not continue.",
            false,
        ));
    }
    if let Some((reason, retry)) = problem {
        reply["reason_code"] = json!(match status {
            "expired" => "review_expired",
            "stopped" => "decision_stopped",
            _ if row.get_str("plan_status").ok() == Some("waiting") => "selection_unavailable",
            _ => "setup_paused",
        });
        reply["reason"] = json!(reason);
        reply["can_retry"] = json!(retry);
    }
    if body.is_none() {
        let public = store::open_intent(state, &receipt).await?;
        reply["workspace_id"] = json!(ids.get_str("workspace").ok());
        reply["agents"] = json!(
            public["agents"]
                .as_array()
                .ok_or(Error::Unavailable)?
                .iter()
                .enumerate()
                .map(|(i, r)| json!({"ref":r,"agent_id":ids.get_str(format!("agent_{i}")).ok()}))
                .collect::<Vec<_>>()
        );
        let departments = public["departments"].as_array().ok_or(Error::Unavailable)?;
        reply["departments"] = json!(
            departments
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    let key = format!("department_{i}");
                    json!({"name":n,"department_id":ids.get_str(&key).ok()})
                })
                .collect::<Vec<_>>()
        );
        reply["problems"] = json!([]);
    }
    Ok(reply)
}
