use super::*;
use crate::{
    models::assistant_cma_creation::{self, AssistantCmaCreation},
    services::{
        assistant_cma_admission::{self as admission, reservation_admin},
        assistant_cma_gateway::{CmaAgent, workspace::Links},
    },
};
use std::time::Duration;

fn failed(reason: &'static str) -> Error {
    Error::Reason(StatusCode::CONFLICT, reason)
}

async fn journal(
    db: &Database,
    h: &Proposal,
    wire: &str,
    deployment: &str,
) -> Result<Option<AssistantCmaCreation>> {
    let key = &parts(h)?.0.steps[1].key;
    let row = transaction_service::durable_database(db)
        .collection::<AssistantCmaCreation>(assistant_cma_creation::COLLECTION_NAME)
        .find_one(doc! {"user_id":&h.user_id,"idempotency_key":key})
        .await?;
    if let Some(r) = &row
        && (r.deployment_fingerprint != deployment
            || r.path != "/api/v1/agents"
            || r.method != "POST"
            || r.request_hash != sandboxes::prepare_creation_request(wire.as_bytes())?.hash)
    {
        return Err(Error::Changed);
    }
    Ok(row)
}

fn receipt(
    value: &Value,
    operation: Option<&str>,
    status: u16,
) -> Result<(String, Option<String>)> {
    if value["failure"]["code"] == LIMIT || value["code"] == LIMIT {
        return Err(failed(LIMIT));
    }
    if status == 409 && value["id"].is_null() && value["code"] == SIGN_IN {
        return Err(failed(SIGN_IN));
    }
    if status >= 500 || status == 429 && value["id"].is_null() {
        return Err(Error::Unavailable);
    }
    if status >= 400 && value["id"].is_null() {
        return Err(failed("cma_refused"));
    }
    let id = remote(value["id"].as_str().ok_or(Error::Unavailable)?)?;
    if operation.is_some_and(|op| op != id) {
        return Err(Error::Changed);
    }
    let agent = match (operation, status, value["status"].as_str()) {
        (_, _, Some("failed" | "cancelled")) => return Err(failed("cma_creation_failed")),
        (None, 200, Some("ready")) | (Some(_), 200, Some("succeeded")) => {
            Some(remote(value["agent_id"].as_str().ok_or(Error::Unavailable)?)?.to_owned())
        }
        (None, 202, Some(_)) | (Some(_), 200, Some(_)) => None,
        _ => return Err(Error::Unavailable),
    };
    Ok((id.into(), agent))
}

pub(super) fn parent(agent: &CmaAgent) -> String {
    canonical_digest(&json!([agent.id, agent.sandbox_id, agent.workspace_id]))
}

pub(super) fn parent_matches(form: &Form, owner: &str, id: &str, agent: &CmaAgent) -> bool {
    agent.id == id
        && agent.owner_id.as_deref() == Some(owner)
        && match &form.parent {
            Parent::New {} => agent.workspace_id.is_some() && agent.sandbox_id.is_some(),
            Parent::Workspace {
                workspace_id,
                sandbox_id,
            } => {
                agent.workspace_id.as_ref() == Some(workspace_id)
                    && agent.sandbox_id.as_ref() == Some(sandbox_id)
            }
        }
}

pub(super) async fn create(
    state: &AppState,
    p: Person,
    h: &Proposal,
    form: &Form,
    payload: &Value,
    ticket: &Ticket,
    set: &mut Document,
) -> Result<Option<String>> {
    let (run, c) = parts(h)?;
    let key = &run.steps[1].key;
    let owner = &h.user_id;
    let wire = payload["wire"].as_str().ok_or(Error::Changed)?;
    let db = &state.db;
    let links = Links::setup(state, &Session(p)).await?;
    if links.deployment != payload["facts"]["deployment"] {
        return Err(Error::Changed);
    }
    let gateway = &links.gateway;
    let row = journal(db, h, wire, &links.deployment).await?;
    if let Some(r) = &row {
        if r.submission_state == "confirmed_not_created" {
            return Err(failed("cma_creation_failed"));
        }
        if r.covered_key.is_some() && r.operation_id.is_none() && r.first_dispatched_at.is_some() {
            let parent = sandboxes::get_owned(db, owner, &r.sandbox_ref_id).await?;
            reservation_admin::recover_covered(db, gateway, &parent, r).await?;
            return Ok(None);
        }
    }
    if let Some(r) = &row
        && c.operation.is_some()
        && c.operation != r.operation_id
    {
        return Err(Error::Changed);
    }
    let op = c
        .operation
        .as_deref()
        .or_else(|| row.as_ref()?.operation_id.as_deref());
    let (status, value) = if let Some(id) = op {
        let v = gateway
            .get_lifecycle(owner, id)
            .await
            .map_err(|_| Error::Unavailable)?;
        if let Some(r) = &row {
            admission::record_creation_observation(db, gateway, owner, &r.cma_service_id, id, &v)
                .await?;
        }
        (200, v)
    } else {
        let (ctx, facts, connects) =
            Context::destination(state, &Session(p), &form.workspace).await?;
        if connects || facts != payload["facts"] {
            return Err(Error::Changed);
        }
        if run.steps[1].attempted_at.is_none() {
            check_choice(state, p, &ctx, &facts, form, Some(key)).await?;
        }
        Box::pin(ctx.links.submit(key, wire, ticket)).await?
    };
    let (operation, agent) = receipt(&value, op, status)?;
    set.insert("cma.operation", operation);
    let phase = value["phase"].as_str().filter(|s| {
        matches!(
            *s,
            "sandbox_creation"
                | "sandbox_startup"
                | "sandbox_ready"
                | "workspace_creation"
                | "agent_creation"
                | "agent_startup"
                | "desktop_preparation"
        )
    });
    set.insert("cma.phase", phase);
    if value["status"] == "waiting_for_connection"
        && value["connection"]["services"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == "cma-credentials"))
    {
        set.extend(doc! {"cma.action":"sign_in","creation.steps.1.reason":SIGN_IN});
    }
    if let Some(id) = &agent {
        let exact = links.agent(id).await?;
        if !parent_matches(form, owner, id, &exact) {
            return Err(Error::Changed);
        }
        set.insert("cma.parent", parent(&exact));
        if matches!(form.parent, Parent::New {}) {
            let saved = journal(db, h, wire, &links.deployment)
                .await?
                .ok_or(Error::Unavailable)?;
            if saved.cma_sandbox_id.is_none() || saved.cma_sandbox_id != exact.sandbox_id {
                return Err(Error::Unavailable);
            }
        }
    }
    Ok(agent)
}

async fn finish(
    db: &Database,
    h: &Proposal,
    mut filter: Document,
    mut set: Document,
    stop: bool,
) -> Result<()> {
    set.extend(doc!{"creation.complete":true,"creation.stopped":stop,"creation.session_id":"","cma.action":null,"cma.finished":bson::DateTime::now()});
    if stop {
        filter.extend(doc! {"cma.spent":null,"cma.grant":null});
    }
    let input = (db, h, filter, set);
    transaction_service::run_db_only(db, &input, |tx, (db, h, filter, set)| {
        Box::pin(async move {
            let mut set = set.clone();
            set.insert("expires_at", apply::expire_version(db, tx, h).await?);
            if db
                .collection::<Proposal>(COLLECTION_NAME)
                .update_one(
                    filter.clone(),
                    doc! {"$set":set,"$inc":{"creation.epoch":1_i64}},
                )
                .session(tx)
                .await?
                .matched_count
                != 1
            {
                return Err(AppError::Conflict("Setup changed".into()));
            }
            Ok(())
        })
    })
    .await
    .map_err(|e| match e {
        AppError::Conflict(_) => Error::Conflict,
        _ => e.into(),
    })
}

pub(super) async fn cancel(state: &AppState, p: Person, h: &Proposal) -> Result<()> {
    let (run, c) = parts(h)?;
    if run.complete && !run.stopped {
        return Err(Error::Conflict);
    }
    let slot = run
        .steps
        .iter()
        .position(|s| s.result.is_none())
        .ok_or(Error::Conflict)?;
    let reason = format!("creation.steps.{slot}.reason");
    if !run.stopped {
        let mut filter = apply::identity(h);
        filter.insert("creation.epoch", run.epoch);
        finish(
            &state.db,
            h,
            filter,
            doc! {&reason:"creation_cancellation_unavailable"},
            true,
        )
        .await?;
    }
    // Withdrawal commits before any best-effort remote cancellation.
    let (_, payload) = store::open(state, h, 1).await?;
    let Ok(links) = Links::setup(state, &Session(p)).await else {
        return Ok(());
    };
    if payload["facts"]["deployment"] != links.deployment {
        return Ok(());
    }
    let wire = payload["wire"].as_str().ok_or(Error::Changed)?;
    let row = journal(&state.db, h, wire, &links.deployment).await?;
    let confirmed = if let Some(r) = row.as_ref().filter(|r| r.first_dispatched_at.is_none()) {
        admission::withdraw_pending(&state.db, r).await.is_ok()
    } else if let Some(r) = row.as_ref().filter(|r| r.covered_key.is_some()) {
        reservation_admin::cancel_covered(
            &state.db,
            &links.gateway,
            &h.user_id,
            &r.sandbox_ref_id,
            r.sandbox_generation,
        )
        .await
        .is_ok_and(|v| !v.pending)
    } else if let Some(op) = c
        .operation
        .as_deref()
        .or_else(|| row.as_ref()?.operation_id.as_deref())
    {
        links.gateway.cancel_creation(&h.user_id, op).await.is_ok()
    } else {
        run.steps[1].attempted_at.is_none()
    };
    if confirmed {
        state
            .db
            .collection::<Proposal>(COLLECTION_NAME)
            .update_one(
                doc! {"_id":&h.id,"user_id":&h.user_id,"creation.stopped":true},
                doc! {"$set":{reason:null}},
            )
            .await?;
    }
    Ok(())
}

pub(in crate::services::assistant_workspaces::setup) async fn drive(
    state: &AppState,
    h: &Proposal,
) -> Result<()> {
    let (run, c) = parts(h)?;
    let slot = run
        .steps
        .iter()
        .position(|s| s.result.is_none())
        .ok_or(Error::Changed)?;
    let step = &run.steps[slot];
    let prefix = format!("creation.steps.{slot}");
    let mut filter = apply::identity(h);
    filter.extend(doc!{"creation.epoch":run.epoch,"creation.session_id":&run.session_id,format!("{prefix}.key"):&step.key,format!("{prefix}.result"):null});
    let deadline = bson::DateTime::from_chrono(h.created_at + chrono::Duration::days(1));
    let db = &transaction_service::durable_database(&state.db);
    let mut set =
        doc! {"cma.action":null,format!("{prefix}.reason"):null,format!("{prefix}.retry"):null};
    let attempt = async {
        let (_, payload) = store::open(state, h, 1).await?;
        let form: Form =
            serde_json::from_value(payload["form"].clone()).map_err(|_| Error::Changed)?;
        let p = Person {
            user: h.user_id.parse().map_err(|_| Error::Invalid)?,
            sid: run.session_id.parse().map_err(|_| Error::Invalid)?,
        };
        if payload["source"] != READY
            || payload["nonce"] != run.nonce
            || payload["confirmed"] != json!(h.created_at)
            || payload["wire"] != form.wire()?
            || form.workspace.as_str() != c.workspace
            || apply::steps_for(h, &Plan::default(), p, false, run.nonce.clone())
                .steps
                .iter()
                .zip(&run.steps)
                .any(|(a, b)| a.key != b.key || a.kind != b.kind || a.index != b.index)
            || run.steps[slot..].iter().any(|s| s.result.is_some())
        {
            return Err(Error::Invalid);
        }
        gate(state, p).await?;
        let ticket = Ticket::lease(h, run, slot, p);
        match slot {
            0 => {
                let (ctx, facts, connects) =
                    Context::destination(state, &Session(p), &form.workspace).await?;
                if facts != payload["facts"] || (connects && !form.connects) {
                    return Err(Error::Changed);
                }
                if connects {
                    ctx.connect_setup(&ticket).await?;
                }
                Ok(Some(c.workspace.clone()))
            }
            1 => Box::pin(create(state, p, h, &form, &payload, &ticket, &mut set)).await,
            _ => {
                Box::pin(permission::execute(
                    state,
                    p,
                    h,
                    &form,
                    &payload["facts"],
                    &ticket,
                    &mut set,
                ))
                .await
            }
        }
    };
    let outcome = if deadline <= bson::DateTime::now() {
        drop(attempt);
        Err(failed("expired"))
    } else {
        tokio::time::timeout(Duration::from_secs(80), Box::pin(attempt))
            .await
            .unwrap_or(Err(Error::Unavailable))
    };
    filter.insert("creation.due_at", doc! {"$gt":bson::DateTime::now()});
    let mut kick = false;
    match outcome {
        Ok(Some(result)) => {
            set.extend(
                doc! {format!("{prefix}.result"):result,"cma.phase":null,"creation.due_at":bson::DateTime::now()},
            );
            if slot == 3 {
                return finish(db, h, filter, set, false).await;
            }
            kick = true;
        }
        e @ (Ok(None)
        | Err(
            Error::Unavailable
            | Error::RetryAfter(..)
            | Error::Reason(_, "cma_waiting" | "connection_failed"),
        )) => {
            let error = e
                .err()
                .filter(|e| matches!(e, Error::RetryAfter(..)))
                .unwrap_or(Error::Unavailable);
            let mut retry = apply::backoff(step.retry.as_ref(), &error, bson::DateTime::now())
                .ok_or(Error::Unavailable)?;
            retry.deadline = deadline;
            set.extend(doc!{"creation.due_at":retry.due_at.min(deadline),format!("{prefix}.retry"):bson::to_bson(&retry).map_err(|_|Error::Unavailable)?});
        }
        Err(e) => {
            let after = db
                .collection::<Proposal>(COLLECTION_NAME)
                .find_one(filter.clone())
                .await?
                .ok_or(Error::Changed)?;
            let (_, c) = parts(&after)?;
            let reason = match e {
                Error::Reason(
                    _,
                    reason @ ("expired"
                    | SLOT
                    | LIMIT
                    | PARENT
                    | SIGN_IN
                    | "cma_refused"
                    | "cma_quota_unavailable"
                    | "cma_permission_unknown"
                    | "cma_registration_failed"
                    | "cma_creation_failed"),
                ) => reason,
                _ if c.spent.is_some() || c.grant.is_some() => {
                    if c.grant.is_some() {
                        "cma_registration_failed"
                    } else {
                        "cma_permission_unknown"
                    }
                }
                _ if slot == 2
                    && h.approved_at
                        .is_none_or(|t| Utc::now() >= t + chrono::Duration::minutes(30)) =>
                {
                    "permission_expired"
                }
                _ if slot == 2 || matches!(e, Error::Refused | Error::Missing) => REVIEW,
                _ => "cma_creation_failed",
            };
            set.insert(format!("{prefix}.reason"), reason);
            if !matches!(reason, REVIEW | "permission_expired") {
                return finish(db, h, filter, set, false).await;
            }
            set.extend(doc! {"creation.due_at":deadline,"cma.action":"review"});
        }
    }
    let saved = db
        .collection::<Proposal>(COLLECTION_NAME)
        .update_one(filter, doc! {"$set":set})
        .await?;
    if kick && saved.matched_count == 1 {
        apply::kick(state, &h.id);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
