use super::*;
use crate::{
    models::assistant_cma_creation::{self, AssistantCmaCreation},
    services::{
        assistant_cma_admission::{self as admission, reservation_admin},
        assistant_cma_gateway::{CmaAgent, workspace::Links},
    },
};
use std::time::Duration;
use tokio::time::{Instant, timeout_at};
mod decision;
use decision::{Decision, Observation, Stage, decide};

const START_FAILED: &str = "cma_agent_start_failed";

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

pub(super) enum Evidence {
    Unknown,
    Allocated(Option<String>),
    Absent,
}

// A stopped job cannot advance its steps. Recovery can still enrich the
// exact creation journal, which is safe to read without contacting CMA.
pub(super) async fn evidence(db: &Database, h: &Proposal, payload: &Value) -> Result<Evidence> {
    let (_, c) = parts(h)?;
    let wire = payload["wire"].as_str().ok_or(Error::Changed)?;
    let deployment = payload["facts"]["deployment"]
        .as_str()
        .ok_or(Error::Changed)?;
    let row = match journal(db, h, wire, deployment).await {
        Ok(Some(row)) => row,
        Ok(None) | Err(Error::Changed) => return Ok(Evidence::Unknown),
        Err(error) => return Err(error),
    };
    if row.creates_sandbox != (payload["form"]["parent"]["kind"] == "new")
        || c.sandbox_generation
            .is_some_and(|g| g != row.sandbox_generation)
        || (c.operation.is_some() && c.operation != row.operation_id)
    {
        return Ok(Evidence::Unknown);
    }
    if row.cma_agent_id.is_some() || (row.creates_sandbox && row.cma_sandbox_id.is_some()) {
        return Ok(Evidence::Allocated(
            row.cma_agent_id.filter(|id| remote(id).is_ok()),
        ));
    }
    let proof = match row.covered_key.as_deref() {
        Some(key) => !key.is_empty(),
        None => {
            row.credential_refusal
                && row.operation_id.is_none()
                && row.first_dispatched_at.is_some()
                && c.sandbox_generation == Some(row.sandbox_generation)
        }
    };
    if !row.creates_sandbox
        || !proof
        || row.submission_state != "confirmed_not_created"
        || row.released_by_inventory
    {
        return Ok(Evidence::Unknown);
    }
    let mut filter = sandboxes::created_filter(&h.user_id);
    filter.extend(doc! {
        "_id":&row.sandbox_ref_id, "generation":row.sandbox_generation,
        "cma_service_id":&row.cma_service_id, "idempotency_key":&row.idempotency_key,
        "request_hash":&row.request_hash, "operation_id":&row.operation_id,
        "submission_state":"confirmed_not_created", "occupies_account_slot":false,
        "cma_sandbox_id":null,
    });
    let released = transaction_service::durable_database(db)
        .collection::<Document>(crate::models::assistant_cma_sandbox::COLLECTION_NAME)
        .find_one(filter)
        .projection(doc! {"_id":1})
        .await?
        .is_some();
    Ok(if released {
        Evidence::Absent
    } else {
        Evidence::Unknown
    })
}

fn receipt(
    value: &Value,
    operation: Option<&str>,
    status: u16,
) -> Result<(String, Option<String>)> {
    if status >= 500 {
        return Err(Error::Unavailable);
    }
    if operation.is_none() && value["id"].is_null() {
        if status == 429 && admission::agent_limit_refusal(value) {
            return Err(failed(LIMIT));
        }
        if status == 429
            && value["status"] == 429
            && value["code"] == "agent_limit_reached"
            && value["type"] == "https://spec.chrono-ai.fun/cma/1.0/problems/agent-limit-reached"
            && ["operation_id", "agent_id", "sandbox_id"]
                .iter()
                .all(|&key| value[key].is_null())
        {
            return Err(failed(PARENT));
        }
        if ["operation_id", "agent_id", "sandbox_id"]
            .iter()
            .all(|&key| value[key].is_null())
            && ((status == 409 && (value["code"] == SIGN_IN || value["error"] == SIGN_IN))
                || (status == 422
                    && value["code"] == "connection_required"
                    && value["services"] == json!(["cma-credentials"])))
        {
            return Err(failed(SIGN_IN));
        }
        if matches!(status, 400 | 401 | 403 | 404 | 409 | 415 | 422) {
            return Err(failed("cma_refused"));
        }
        return Err(Error::Unavailable);
    }
    let id = remote(value["id"].as_str().ok_or(Error::Unavailable)?)?;
    if operation.is_some_and(|op| op != id) {
        return Err(Error::Changed);
    }
    let agent = match (operation, status, value["status"].as_str()) {
        (Some(_), 200, Some("failed" | "cancelled"))
        | (None, 409 | 429, Some("failed" | "cancelled")) => {
            return Err(failed(if value["failure"]["code"] == LIMIT {
                LIMIT
            } else {
                "cma_creation_failed"
            }));
        }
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

pub(super) fn deleted(agent: &CmaAgent) -> bool {
    matches!(agent.status.as_str(), "deleted" | "deleting")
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
    check_by: Instant,
    set: &mut Document,
) -> Result<Option<String>> {
    let (run, c) = parts(h)?;
    let ticket = Ticket::lease(h, run, 1, p);
    let key = &run.steps[1].key;
    let owner = &h.user_id;
    let wire = payload["wire"].as_str().ok_or(Error::Changed)?;
    let db = &state.db;
    let links = Links::setup(state, &Session(p)).await?;
    if links.deployment != payload["facts"]["deployment"] {
        return Err(Error::Unavailable);
    }
    let gateway = &links.gateway;
    let row = journal(db, h, wire, &links.deployment).await?;
    if let Some(r) = &row {
        // A legacy 409 releases the reservation even on a replay after a
        // lost reply. Reacquire with the same key and keep any earlier
        // uncertainty. Only a pre-admission refusal permits a covered retry.
        let signing_in = c.action.as_deref() == Some("sign_in") && c.operation.is_none();
        if r.submission_state == "confirmed_not_created"
            && ((r.covered_key.is_some() && !r.credential_refusal)
                || (!c.credential_retry && !signing_in))
        {
            return Err(failed("cma_creation_failed"));
        }
        if r.covered_key.is_some()
            && !r.credential_refusal
            && r.operation_id.is_none()
            && r.first_dispatched_at.is_some()
            && !c.credential_retry
        {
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
    // Accepted operations continue polling. Only a new submission can
    // receive a synchronous request for consent.
    let caller_enabled = if op.is_none() && c.agent.is_none() {
        match consent::dispatch(state, p, &links, c).await? {
            consent::Dispatch::Wait => {
                set.extend(doc! {"cma.action":"sign_in","creation.steps.1.reason":SIGN_IN});
                return Ok(None);
            }
            consent::Dispatch::Ordinary => false,
            consent::Dispatch::CallerEnabled => true,
        }
    } else {
        false
    };
    if c.action.as_deref() == Some("sign_in") {
        set.extend(doc! {"cma.action":null,"creation.steps.1.reason":null});
    }
    // Mutable details can require a new permission review, but they cannot
    // change the identity, bytes or key of an already dispatched creation.
    let (status, value) = if let Some(id) = &c.agent {
        let operation = op.ok_or(Error::Unavailable)?;
        (
            200,
            json!({"id":operation,"status":"succeeded","agent_id":id}),
        )
    } else if let Some(id) = op {
        let v = gateway
            .get_lifecycle(owner, id)
            .await
            .map_err(|_| Error::Unavailable)?;
        (200, v)
    } else if run.steps[1].attempted_at.is_some() {
        Box::pin(links.submit(key, wire, &ticket)).await?
    } else {
        let (ctx, facts, connects) =
            Context::destination(state, &Session(p), &form.workspace).await?;
        if !same_identity(&facts, &payload["facts"]) {
            return Err(Error::Unavailable);
        }
        if connects || !reviewed(c, &facts, &payload["facts"]) {
            return Err(Error::Changed);
        }
        let (choice, _) = current_choice(state, p, &ctx, &facts, form, Some(key)).await?;
        if choice["review"] != c.reviewed_choice.as_deref().unwrap_or(&form.review) {
            return Err(Error::Changed);
        }
        Box::pin(ctx.links.submit(key, wire, &ticket)).await?
    };
    let earlier_unknown = ticket.earlier_creation_uncertain;
    let outcome = if caller_enabled && admission::consent_required(status, &value) {
        Err(failed(SIGN_IN))
    } else {
        receipt(&value, op, status)
    };
    let (operation, agent) = match outcome {
        Err(Error::Reason(_, SIGN_IN)) => {
            set.extend(
                doc! {"cma.action":"sign_in","creation.steps.1.reason":SIGN_IN,
                "cma.credential_retry":!earlier_unknown},
            );
            return Ok(None);
        }
        Err(error @ Error::Reason(_, "cma_creation_failed" | LIMIT)) if !value["id"].is_null() => {
            // receipt checked the operation identity and terminal status. This
            // ID can warn the owner, but can never authorize a permission.
            if !value["agent_id"].is_null() {
                let id = remote(value["agent_id"].as_str().ok_or(Error::Unavailable)?)?;
                set.insert("cma.failed_agent", id);
                // A failed operation can leave a starting or restartable agent.
                // An inconclusive read must preserve the original terminal error.
                if value["status"] == "failed"
                    && Instant::now() < check_by
                    && let Ok(Ok(exact)) = timeout_at(check_by, links.agent(id)).await
                    && (exact.status == "failed" || deleted(&exact))
                    && parent_matches(form, owner, id, &exact)
                    && (value["sandbox_id"].is_null()
                        || value["sandbox_id"].as_str() == exact.sandbox_id.as_deref())
                    && row.as_ref().is_none_or(|r| {
                        r.cma_agent_id.as_deref().is_none_or(|saved| saved == id)
                            && (r.cma_sandbox_id.is_none() || r.cma_sandbox_id == exact.sandbox_id)
                    })
                {
                    return Err(failed(START_FAILED));
                }
            }
            return Err(error);
        }
        Err(Error::Reason(_, reason))
            if op.is_none()
                && value["id"].is_null()
                && (earlier_unknown
                    || (reason == LIMIT && !matches!(form.parent, Parent::New {}))
                    || (reason == PARENT && !matches!(form.parent, Parent::Workspace { .. }))) =>
        {
            return Err(Error::Unavailable);
        }
        other => other?,
    };
    if let Some(id) = &agent
        && c.agent.is_none()
    {
        let mut live = ticket.live();
        live.insert("cma.agent", bson::Bson::Null);
        let saved = transaction_service::durable_database(db)
            .collection::<Proposal>(COLLECTION_NAME)
            .update_one(
                live,
                doc! {"$set":{"cma.agent":id,"cma.operation":&operation}},
            )
            .await?;
        if saved.matched_count != 1 {
            return Err(Error::Changed);
        }
    }
    set.insert("cma.operation", &operation);
    // A deleted agent may already have lost its parent. Check the exact
    // owner and ID before journal enrichment requires the parent to exist.
    let exact = if let Some(id) = &agent {
        let exact = links.agent(id).await?;
        if deleted(&exact) {
            return Err(failed(AGENT_DELETED));
        }
        if !parent_matches(form, owner, id, &exact) {
            return Err(Error::Unavailable);
        }
        Some(exact)
    } else {
        None
    };
    if agent.is_some() || value["agent_id"].is_null() {
        // A pending ID is never a permission target. Defer journal enrichment
        // until the successful receipt above, including stored POST replies.
        if let Some(r) = journal(db, h, wire, &links.deployment).await? {
            if r.operation_id.as_ref() != Some(&operation) {
                return Err(Error::Unavailable);
            }
            if r.submission_state != "confirmed" {
                admission::record_creation_observation(
                    db,
                    gateway,
                    owner,
                    &r.cma_service_id,
                    &operation,
                    &value,
                )
                .await?;
            }
        }
    }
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
    if let (Some(id), Some(exact)) = (&agent, exact) {
        set.insert("cma.parent", parent(&exact));
        if matches!(form.parent, Parent::New {}) {
            let saved = journal(db, h, wire, &links.deployment)
                .await?
                .ok_or(Error::Unavailable)?;
            if saved.cma_agent_id.as_ref() != Some(id)
                || saved.cma_sandbox_id.is_none()
                || saved.cma_sandbox_id != exact.sandbox_id
            {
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

pub(super) async fn end_deleted_review(
    state: &AppState,
    p: Person,
    h: &Proposal,
    filter: Document,
    slot: usize,
) -> Result<()> {
    let (run, c) = parts(h)?;
    let observed = Observation::Attempt(Err(failed(AGENT_DELETED)));
    let Decision::Fail(reason) = decide(Stage::of(run, c), observed, false, false) else {
        return Err(Error::Conflict);
    };
    let set = doc! {format!("creation.steps.{slot}.reason"):reason};
    finish(&state.db, h, filter, set, false).await?;
    let _ = settle(state, p, &h.id).await;
    Ok(())
}

pub(super) async fn cancel(state: &AppState, p: Person, h: &Proposal) -> Result<()> {
    let (run, c) = parts(h)?;
    if !run.stopped
        && decide(Stage::of(run, c), Observation::Cancel, false, false) != Decision::Stop
    {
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
    let _ = settle(state, p, &h.id).await;
    Ok(())
}

async fn settle(state: &AppState, p: Person, id: &str) -> Result<()> {
    // Dispatch can win between the owner's read and the committed stop.
    let h = transaction_service::durable_database(&state.db)
        .collection::<Proposal>(COLLECTION_NAME)
        .find_one(
            doc! {"_id":id,"phase":PHASE,"user_id":p.user.to_string(),"creation.complete":true},
        )
        .await?
        .ok_or(Error::Missing)?;
    let (run, c) = parts(&h)?;
    let (_, payload) = store::open(state, &h, 1).await?;
    let wire = payload["wire"].as_str().ok_or(Error::Changed)?;
    let deployment = payload["facts"]["deployment"]
        .as_str()
        .ok_or(Error::Changed)?;
    let row = journal(&state.db, &h, wire, deployment).await?;
    let no_unknown_send = run.steps[1].attempted_at.is_none() || c.credential_retry;
    let confirmed = if row
        .as_ref()
        .is_some_and(|r| r.credential_refusal && r.submission_state == "confirmed_not_created")
    {
        true
    } else if let Some(r) = row.as_ref().filter(|r| r.first_dispatched_at.is_none()) {
        // Withdrawal releases this generation even if an older send is unresolved.
        admission::withdraw_pending(&state.db, r).await.is_ok() && no_unknown_send
    } else {
        let links = Links::setup(state, &Session(p)).await?;
        if deployment != links.deployment {
            return Err(Error::Changed);
        }
        if let Some(r) = row.as_ref().filter(|r| r.covered_key.is_some()) {
            if !run.stopped {
                let parent = sandboxes::get_owned(&state.db, &h.user_id, &r.sandbox_ref_id).await?;
                reservation_admin::recover_covered(&state.db, &links.gateway, &parent, r).await?;
                return Ok(());
            }
            reservation_admin::cancel_covered(
                &state.db,
                &links.gateway,
                &h.user_id,
                &r.sandbox_ref_id,
                r.sandbox_generation,
            )
            .await
            .is_ok_and(|v| !v.pending)
        } else if !run.stopped {
            return Ok(());
        } else if let Some(op) = c
            .operation
            .as_deref()
            .or_else(|| row.as_ref()?.operation_id.as_deref())
        {
            match links.gateway.cancel_creation(&h.user_id, op).await {
                Ok(Some(agent)) => {
                    if let Some(row) = &row {
                        admission::record_cancel_agent(&state.db, row, op, agent).await?;
                    } else {
                        // An existing, untracked parent has no creation journal.
                        // Keep the ID for display only, never as a grant target.
                        state
                            .db
                            .collection::<Proposal>(COLLECTION_NAME)
                            .update_one(
                                doc! {"_id":&h.id,"user_id":&h.user_id,"creation.stopped":true,
                                "cma.operation":op,"cma.failed_agent":null},
                                doc! {"$set":{"cma.failed_agent":agent}},
                            )
                            .await?;
                    }
                    false
                }
                Ok(None) => true,
                Err(_) => false,
            }
        } else {
            // Dispatch clears credential_retry in the same transaction as attempted_at.
            no_unknown_send
        }
    };
    if confirmed && run.stopped {
        let slot = run
            .steps
            .iter()
            .position(|s| s.result.is_none())
            .ok_or(Error::Changed)?;
        let reason = format!("creation.steps.{slot}.reason");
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
    // Keep an unanswered wait on a transient lookup failure. Only clear it
    // after finding an accepted operation or authorizing a real submission.
    if slot == 1 && c.operation.is_none() && c.action.as_deref() == Some("sign_in") {
        set.extend(doc! {"cma.action":"sign_in","creation.steps.1.reason":SIGN_IN});
    }
    let p = Person {
        user: h.user_id.parse().map_err(|_| Error::Invalid)?,
        sid: run.session_id.parse().map_err(|_| Error::Invalid)?,
    };
    let attempt_end = Instant::now() + Duration::from_secs(80);
    let attempt = async {
        let (_, payload) = store::open(state, h, 1).await?;
        let form: Form =
            serde_json::from_value(payload["form"].clone()).map_err(|_| Error::Changed)?;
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
        let facts = &payload["facts"];
        if facts["workspace"] != c.workspace
            || facts["subject"] != h.user_id
            || facts["runtime"]
                != json!(
                    state
                        .workspaces
                        .as_ref()
                        .and_then(|w| w.cma_runtime.as_ref())
                )
        {
            return Err(Error::Unavailable);
        }
        match gate(state, p).await {
            Err(Error::Missing) => return Err(failed("cma_feature_disabled")),
            Err(Error::Refused) if !super::super::super::enabled(&state.db, &h.user_id).await? => {
                return Err(failed("cma_feature_disabled"));
            }
            other => other?,
        }
        match slot {
            0 => {
                let (ctx, facts, connects) =
                    Context::destination(state, &Session(p), &form.workspace).await?;
                if !same_identity(&facts, &payload["facts"]) {
                    return Err(Error::Unavailable);
                }
                if !reviewed(c, &facts, &payload["facts"])
                    || (connects && !c.reviewed_connects.unwrap_or(form.connects))
                {
                    return Err(Error::Changed);
                }
                if connects {
                    ctx.connect_setup(&Ticket::lease(h, run, slot, p)).await?;
                }
                Ok(Some(c.workspace.clone()))
            }
            1 => {
                // End the optional agent check before the attempt timeout can turn
                // an already failed operation into another retry.
                let check_by = attempt_end - Duration::from_secs(1);
                Box::pin(create(state, p, h, &form, &payload, check_by, &mut set)).await
            }
            _ => {
                Box::pin(permission::execute(
                    state,
                    p,
                    h,
                    &form,
                    &payload["facts"],
                    &Ticket::lease(h, run, slot, p),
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
        timeout_at(attempt_end, Box::pin(attempt))
            .await
            .unwrap_or(Err(Error::Unavailable))
    };
    filter.insert("creation.due_at", doc! {"$gt":bson::DateTime::now()});
    // Dispatch, receipt and spend can commit inside the attempt, even on
    // timeout. Re-read under the original lease before choosing any transition.
    let Some(after) = db
        .collection::<Proposal>(COLLECTION_NAME)
        .find_one(filter.clone())
        .await?
    else {
        return Ok(());
    };
    let (active, current) = parts(&after)?;
    let stage = Stage::of(active, current);
    let observed = if matches!(outcome, Err(Error::Reason(_, AGENT_DELETED))) {
        Observation::Attempt(outcome)
    } else if outcome.is_err() && matches!(p.revalidate(state).await, Err(AppError::Forbidden(_))) {
        Observation::SessionLost
    } else if stage == Stage::Agent
        && slot == 2
        && matches!(outcome, Err(Error::Changed))
        && h.approved_at
            .is_none_or(|t| Utc::now() >= t + chrono::Duration::minutes(30))
    {
        Observation::ConsentExpired
    } else {
        Observation::Attempt(outcome)
    };
    let mut kick = false;
    match decide(
        stage,
        observed,
        deadline <= bson::DateTime::now(),
        slot == 3,
    ) {
        Decision::Reject | Decision::Stop => return Ok(()),
        Decision::Ready(result) => {
            set.insert(format!("{prefix}.result"), result);
            return finish(db, h, filter, set, false).await;
        }
        Decision::Advance(result) => {
            set.extend(doc! {format!("{prefix}.result"):result,"cma.phase":null,"creation.due_at":bson::DateTime::now()});
            kick = true;
        }
        Decision::Retry(error) => {
            let mut retry = apply::backoff(step.retry.as_ref(), &error, bson::DateTime::now())
                .ok_or(Error::Unavailable)?;
            retry.deadline = deadline;
            set.extend(doc!{"creation.due_at":retry.due_at.min(deadline),format!("{prefix}.retry"):bson::to_bson(&retry).map_err(|_|Error::Unavailable)?});
        }
        Decision::Review(reason) => {
            set.extend(doc!{format!("{prefix}.reason"):reason,"creation.due_at":deadline,"cma.action":"review"});
        }
        Decision::Fail(reason) => {
            set.insert(format!("{prefix}.reason"), reason);
            finish(db, h, filter, set, false).await?;
            let _ = settle(state, p, &h.id).await;
            return Ok(());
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
