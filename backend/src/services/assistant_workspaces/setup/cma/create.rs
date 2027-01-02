//! A private, signed form. Only this sealed proposal phase may dispatch agent creation.
use super::super::schema;
use super::*;
use crate::models::workspace_proposal::{CmaSetup, Creation};
use crate::services::oauth_app_consent::after_press::Press;
use crate::services::{assistant_cma_sandbox_service as sandboxes, assistant_team_service as team};
use apply::Ticket;
use links::Context;
use reqwest::StatusCode;
use serde::Serialize;

mod consent;
pub(crate) use consent::{Allow, allow, sandbox_sign_in_allowed};
mod permission;
mod worker;
pub(crate) use permission::{Accept, Permit, review};
pub(in crate::services::assistant_workspaces::setup) use worker::drive;
#[cfg(test)]
mod tests;

const MAX_OPEN_CREATIONS: u64 = 3;
pub(crate) const PHASE: &str = "cma_create";
pub(crate) const READY: &str = "assistant:workspace-cma-agent-create-v1";
pub(crate) const SLOT: &str = "cma_sandbox_account_slot_occupied";
pub(crate) const HELD: &str = "cma_sandbox_slot_held";
const PARENT: &str = "cma_parent_unavailable";
const LIMIT: &str = "sandbox_limit_reached";
const SIGN_IN: &str = "sandbox_credential_setup_required";
const REVIEW: &str = "permission_review_required";
const AGENT_DELETED: &str = "cma_agent_deleted";
const LINK_CHANGED: &str = "cma_link_changed";
const LINK_ENDED: &str = "cma_link_ended";

pub(crate) struct Session(Person);
impl Session {
    pub(crate) fn person(&self) -> (Person, String) {
        (self.0, self.0.user.to_string())
    }
}

pub(crate) async fn gate(state: &AppState, p: Person) -> Result<()> {
    Actor::Human(p).check(state, true).await?;
    for cap in [CREATE_READY, super::READY, READY] {
        security_readiness_service::require_serving(&state.db, cap).await?;
    }
    if !flags::personal_flag_enabled(
        &state.db,
        &p.user.to_string(),
        flags::WORKSPACE_CMA_FLAG_KEY,
    )
    .await?
    {
        return Err(Error::Missing);
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Parent {
    New {},
    Workspace {
        sandbox_id: String,
        workspace_id: String,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Form {
    workspace: WorkspaceId,
    parent: Parent,
    review: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) consent_review: Option<String>,
    name: String,
    system_prompt: String,
    preset: links::Preset,
    duration_days: i64,
    payer: String,
    connects: bool,
}

impl Form {
    fn wire(&self) -> Result<String> {
        if self.payer != "self"
            || !matches!(self.duration_days, 1 | 7 | 14 | 30)
            || self.name.trim() != self.name
            || self.name.len() > 80
            || !schema::visible_name(&self.name, 64)
            || self.system_prompt.trim().is_empty()
            || !schema::visible_text(&self.system_prompt, 8192)
        {
            return Err(Error::Invalid);
        }
        let mut body = json!({"name":self.name,"title_mode":"named","profile":{"system_prompt":self.system_prompt,"permission_mode":self.preset}});
        if let Parent::Workspace {
            workspace_id,
            sandbox_id,
        } = &self.parent
        {
            remote(sandbox_id)?;
            remote(workspace_id)?;
            body["workspace_id"] = json!(workspace_id);
        }
        Ok(body.to_string())
    }
}

fn remote(id: &str) -> Result<&str> {
    validate_remote_id(id).map_err(|_| Error::Invalid)?;
    Ok(id)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    workspace: WorkspaceId,
    cursor: Option<String>,
    sandbox: Option<String>,
}

fn quota(value: &Value) -> Option<Value> {
    let (used, limit, free) = (
        value["used"].as_u64()?,
        value["limit"].as_u64()?,
        value["available"].as_u64()?,
    );
    (free == limit.saturating_sub(used)).then(|| json!({"used":used,"limit":limit,"free":free}))
}

fn choice(
    facts: &Value,
    connects: bool,
    parent: Parent,
    label: &str,
    block: Option<&str>,
) -> Value {
    let review = block
        .is_none()
        .then(|| canonical_digest(&json!([facts, connects, parent, label, "self", "owner"])));
    json!({"parent":parent,"label":label,"blocked_by":block.into_iter().collect::<Vec<_>>(),"review":review})
}

async fn slot(
    db: &Database,
    owner: &str,
    exclude: Option<&str>,
    only: Option<&str>,
) -> Result<Option<&'static str>> {
    let mut filter = sandboxes::created_filter(owner);
    filter.insert("occupies_account_slot", true);
    if let Some(key) = exclude {
        filter.insert("idempotency_key", doc! {"$ne":key});
    }
    if let Some(key) = only {
        filter.insert("idempotency_key", key);
    }
    let row = transaction_service::durable_database(db)
        .collection::<Document>(crate::models::assistant_cma_sandbox::COLLECTION_NAME)
        .find_one(filter)
        .projection(doc! {"cma_sandbox_id":1,"admission_state":1})
        .await?;
    Ok(row.map(|r| {
        if r.get_str("cma_sandbox_id").is_err()
            && matches!(
                r.get_str("admission_state"),
                Ok("reserved" | "creating" | "unknown")
            )
        {
            HELD
        } else {
            SLOT
        }
    }))
}

fn same_identity(facts: &Value, original: &Value) -> bool {
    ["subject", "workspace", "deployment", "runtime"]
        .iter()
        .all(|&k| !facts[k].is_null() && facts[k] == original[k])
}

fn reviewed(c: &CmaSetup, facts: &Value, original: &Value) -> bool {
    c.reviewed_facts.as_ref().map_or_else(
        || facts == original,
        |digest| canonical_digest(facts) == *digest,
    )
}

async fn choices(
    state: &AppState,
    lookup: consent::Lookup<'_>,
    ctx: &Context<'_>,
    facts: &Value,
    connects: bool,
    sandbox: Option<&str>,
    own_key: Option<&str>,
) -> Result<(Value, Option<consent::Plan>)> {
    let mut out = json!({"workspace":facts["workspace"],"workspace_name":facts["name"],"payer":"self","connects":connects});
    let (raw, plan) = if own_key.is_none() {
        consent::requirements(state, lookup, &ctx.links, sandbox.is_none()).await?
    } else if sandbox.is_none() {
        (ctx.links.quota().await.unwrap_or_default(), None)
    } else {
        (Value::Null, None)
    };
    if let Some(id) = sandbox {
        let (max, rows) = ctx.links.places(remote(id)?).await?;
        let mut places = vec![];
        for row in rows {
            let Some(w) = row["id"].as_str() else {
                return Err(Error::Unavailable);
            };
            if row["sandbox_id"] != id || remote(w).is_err() {
                return Err(Error::Unavailable);
            }
            let blocked =
                row["status"] != "ready" || row["agent_count"].as_u64().is_none_or(|n| n >= max);
            let parent = Parent::Workspace {
                sandbox_id: id.into(),
                workspace_id: w.into(),
            };
            places.push(choice(
                facts,
                connects,
                parent,
                &links::label(row["name"].as_str().unwrap_or(w)),
                blocked.then_some(PARENT),
            ));
        }
        out["choices"] = json!(places);
    } else {
        let owner = lookup.owner();
        let occupied = slot(&state.db, &owner, own_key, None).await?;
        let enabled = flags::personal_flag_enabled(
            &state.db,
            &owner,
            flags::ASSISTANT_CMA_SANDBOXES_FLAG_KEY,
        )
        .await?;
        let quota = quota(&raw["sandboxes"]);
        let block = if !enabled {
            Some("cma_not_available")
        } else {
            occupied.or_else(|| {
                quota
                    .as_ref()
                    .and_then(|q| (q["free"] == 0).then_some(LIMIT))
            })
        };
        out["slot"] = json!({"used":u8::from(occupied.is_some()),"limit":1});
        out["quota"] = json!(quota);
        out["manage_url"] = json!(ctx.links.manage_url().await?);
        out["choices"] = json!([choice(
            facts,
            connects,
            Parent::New {},
            "New Sandbox",
            block
        )]);
    }
    Ok((out, plan))
}

async fn current_choice(
    state: &AppState,
    p: Person,
    ctx: &Context<'_>,
    facts: &Value,
    form: &Form,
    key: Option<&str>,
) -> Result<(Value, Option<consent::Plan>)> {
    let sandbox = match &form.parent {
        Parent::Workspace { sandbox_id, .. } => Some(sandbox_id.as_str()),
        _ => None,
    };
    let owner = p.user.to_string();
    let lookup = consent::Lookup::Existing(&state.db, &owner);
    let (out, plan) = choices(state, lookup, ctx, facts, form.connects, sandbox, key).await?;
    let mut matches = out["choices"]
        .as_array()
        .ok_or(Error::Unavailable)?
        .iter()
        .filter(|v| v["parent"] == json!(form.parent));
    let selected = matches
        .next()
        .ok_or(Error::Reason(StatusCode::CONFLICT, PARENT))?;
    for reason in [SLOT, HELD, LIMIT, PARENT, "cma_not_available"] {
        if selected["blocked_by"][0] == reason {
            let status = if matches!(reason, SLOT | HELD | LIMIT | PARENT) {
                StatusCode::CONFLICT
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            };
            if key.is_some() && reason == "cma_not_available" {
                return Err(Error::Reason(status, "cma_feature_disabled"));
            }
            return Err(Error::Reason(status, reason));
        }
    }
    if matches.next().is_some() {
        return Err(Error::Changed);
    }
    Ok((selected.clone(), plan))
}

pub(crate) async fn options(
    state: &AppState,
    p: Person,
    q: Query,
    places: bool,
    interactive: bool,
) -> Result<Value> {
    if places != q.sandbox.is_some() || places && q.cursor.is_some() {
        return Err(Error::Invalid);
    }
    gate(state, p).await?;
    let (ctx, facts, connects) = Context::destination(state, &Session(p), &q.workspace).await?;
    let owner = p.user.to_string();
    let lookup = if interactive {
        consent::Lookup::Review(state, consent::browser(p))
    } else {
        consent::Lookup::Existing(&state.db, &owner)
    };
    let (mut out, plan) = choices(
        state,
        lookup,
        &ctx,
        &facts,
        connects,
        q.sandbox.as_deref(),
        None,
    )
    .await?;
    if let Some(plan) = plan {
        plan.offer(
            state,
            consent::browser(p),
            out["choices"].as_array_mut().ok_or(Error::Unavailable)?,
        )
        .await
        .map_err(consent::error)?;
    }
    if !places {
        let page = ctx.links.sandboxes(q.cursor.as_deref()).await?;
        out["sandboxes"] = page["items"].clone();
        out["next_cursor"] = page["next_cursor"].clone();
    }
    Ok(out)
}

async fn load(state: &AppState, p: Person, id: &str) -> Result<Proposal> {
    p.revalidate(state).await?;
    transaction_service::durable_database(&state.db)
        .collection::<Proposal>(COLLECTION_NAME)
        .find_one(doc! {"_id":id,"user_id":p.user.to_string(),"phase":PHASE,"expires_at":{"$gt":bson::DateTime::now()}})
        .await?
        .ok_or(Error::Missing)
}

pub(crate) async fn confirm(
    state: &AppState,
    p: Person,
    key: &str,
    form: Form,
) -> Result<(bool, Value, Option<Press>)> {
    let (accepted, job, press) = record_confirmation(state, p, key, form).await?;
    if accepted {
        apply::kick(state, &job.id);
    }
    Ok((
        accepted,
        consent::present(state, p, &job, false).await?,
        press,
    ))
}

async fn record_confirmation(
    state: &AppState,
    p: Person,
    key: &str,
    mut form: Form,
) -> Result<(bool, Proposal, Option<Press>)> {
    p.revalidate(state).await?;
    let key = Uuid::parse_str(key).map_err(|_| Error::Invalid)?;
    // The proof expires. Retries identify the durable form, never its JWT.
    let token = form.consent_review.take();
    let body = canonical_digest(&json!(form));
    let owner = p.user.to_string();
    let receipt_id = canonical_digest(&json!([PHASE, owner, key]));
    let db = &transaction_service::durable_database(&state.db);
    let lookup = doc! {"_id":&receipt_id,"user_id":&owner,"phase":"proposal"};
    let rows = db.collection::<Proposal>(COLLECTION_NAME);
    let existing = rows.find_one(lookup.clone()).await?;
    let mut accepted = false;
    let mut press = None;
    let record = if let Some(r) = existing {
        r
    } else {
        let wire = form.wire()?;
        gate(state, p).await?;
        let (ctx, facts, connects) =
            Context::destination(state, &Session(p), &form.workspace).await?;
        if connects != form.connects {
            return Err(Error::Changed);
        }
        let (choice, plan) = current_choice(state, p, &ctx, &facts, &form, None).await?;
        if choice["review"] != form.review {
            return Err(Error::Changed);
        }
        let approval = match (&plan, token) {
            (Some(plan), Some(token)) => Some(
                plan.verify(state, consent::browser(p), &form.review, &token)
                    .map_err(consent::error)?,
            ),
            (None, None) => None,
            _ => return Err(Error::Changed),
        };
        let mut head = store::initial_for(
            &owner,
            &format!("nyxa-{}", Uuid::new_v4().simple()),
            &Uuid::new_v4().to_string(),
        )?;
        head.phase = PHASE.into();
        head.generation = 1;
        head.approved_at = Some(head.created_at);
        head.expires_at = head.created_at + chrono::Duration::days(8);
        head.draft_expires_at = Some(head.expires_at);
        let nonce = Uuid::new_v4().to_string();
        let payload = json!({"source":READY,"nonce":nonce,"form":form,"facts":facts,"wire":wire,"access":"owner",
            "confirmed":head.created_at,"deadline":head.created_at+chrono::Duration::days(1)});
        store::bind_intent(&mut head, &payload);
        let mut version = head.clone();
        version.phase = "proposal".into();
        version.id = Uuid::new_v4().to_string();
        store::seal(state, &mut version, &payload).await?;
        let mut receipt = version.clone();
        receipt.id = receipt_id;
        receipt.proposal_id = format!("receipt-{}", head.id);
        receipt.expires_at =
            chrono::DateTime::from_timestamp(253402300799, 0).ok_or(Error::Invalid)?;
        let reference = json!({"body":body,"job":head.id});
        store::bind_intent(&mut receipt, &reference);
        store::seal(state, &mut receipt, &reference).await?;
        head.cma = Some(CmaSetup {
            consent_stamp: plan.map(|plan| plan.stamp),
            workspace: form.workspace.as_str().into(),
            ..Default::default()
        });
        head.creation = Some(apply::steps_for(&head, &Plan::default(), p, false, nonce));
        let title = format!("New agent: {}", form.name);
        let input = (
            state,
            db,
            p,
            &lookup,
            &head,
            &version,
            &receipt,
            &title,
            approval.as_ref(),
        );
        let (created, r) = transaction_service::run_db_only(
            db,
            &input,
            |tx, &(state, db, p, lookup, h, v, r, title, approval)| {
                Box::pin(async move {
                    store::recheck(tx, db, &h.user_id, Actor::Human(p)).await?;
                    let rows = db.collection::<Proposal>(COLLECTION_NAME);
                    if let Some(saved) = rows.find_one(lookup.clone()).session(&mut *tx).await? {
                        return Ok(Some((false, saved)));
                    }
                    // recheck writes this person's erasure fence. Concurrent
                    // confirms retry the transaction with a fresh count.
                    if rows
                        .count_documents(open_filter(&h.user_id))
                        .session(&mut *tx)
                        .await?
                        >= MAX_OPEN_CREATIONS
                    {
                        return Ok(None);
                    }
                    if let Some(approval) = approval {
                        approval.commit(db, tx, &consent::actor(p)).await?;
                    }
                    let bot = team::ensure_nyxbot_in_session(db, &h.user_id, tx).await?;
                    Box::pin(plans::chat(state, tx, h, &bot, title, "")).await?;
                    rows.insert_many([h, v, r]).session(&mut *tx).await?;
                    store::audit_plan(tx, db, None, h, "workspace_cma_create").await?;
                    Ok(Some((true, r.clone())))
                })
            },
        )
        .await
        .map_err(consent::error)?
        .ok_or(Error::Reason(
            StatusCode::CONFLICT,
            "cma_creation_limit_reached",
        ))?;
        accepted = created;
        if created {
            press = approval.map(|a| a.after_press());
        }
        r
    };
    let saved = store::open_intent(state, &record).await?;
    if saved["body"] != body {
        return Err(Error::Reason(
            StatusCode::CONFLICT,
            "cma_creation_idempotency_conflict",
        ));
    }
    let id = saved["job"].as_str().ok_or(Error::Unavailable)?;
    let job = load(state, p, id).await.map_err(|e| {
        if e == Error::Missing {
            Error::Reason(StatusCode::GONE, "expired")
        } else {
            e
        }
    })?;
    Ok((accepted, job, press))
}

fn parts(h: &Proposal) -> Result<(&Creation, &CmaSetup)> {
    h.creation
        .as_ref()
        .zip(h.cma.as_ref())
        .filter(|(r, _)| r.steps.len() == 4)
        .ok_or(Error::Changed)
}

async fn progress(state: &AppState, h: &Proposal) -> Result<Value> {
    let (_, payload) = store::open(state, h, 1).await?;
    describe(state, h, &payload).await
}

async fn describe(state: &AppState, h: &Proposal, payload: &Value) -> Result<Value> {
    let (run, c) = parts(h)?;
    let step = run
        .steps
        .iter()
        .find(|s| s.result.is_none())
        .unwrap_or(&run.steps[3]);
    let status = if run.stopped {
        "cancelled"
    } else if run.complete {
        if step.result.is_some() {
            "ready"
        } else {
            "failed"
        }
    } else if c.action.is_some() {
        "waiting"
    } else {
        "running"
    };
    let login = if status == "waiting" && c.action.as_deref() == Some("sign_in") {
        crate::services::assistant_cma_gateway::credential_setup_deployment(&state.db, &h.user_id)
            .await
            .filter(|(deployment, _)| payload["facts"]["deployment"] == *deployment)
            .map(|(_, url)| url)
    } else {
        None
    };
    let poll = (!run.complete && c.action.as_deref() != Some("review"))
        .then_some(step.retry.as_ref().map_or(3, |r| r.delay_seconds));
    let end = c.finished.map(|v| v.to_chrono()).unwrap_or_else(Utc::now);
    let mut reason = step.reason.as_deref();
    let stopped = run.stopped || (status == "failed" && reason == Some("expired"));
    let mut agent = run.steps[1]
        .result
        .as_ref()
        .or(c.agent.as_ref())
        .or(c.failed_agent.as_ref());
    let own_slot =
        if run.complete && status != "ready" && payload["form"]["parent"]["kind"] == "new" {
            slot(&state.db, &h.user_id, None, Some(&run.steps[1].key)).await?
        } else {
            None
        };
    let slot_reason = own_slot.filter(|&reason| reason == HELD);
    let evidence = if stopped && agent.is_none() && run.steps[1].attempted_at.is_some() {
        worker::evidence(&state.db, h, payload).await?
    } else {
        worker::Evidence::Unknown
    };
    if let worker::Evidence::Allocated(id) = &evidence {
        agent = id.as_ref();
    }
    let absent = matches!(evidence, worker::Evidence::Absent)
        && c.spent.is_none()
        && c.grant.is_none()
        && own_slot.is_none();
    if absent && run.stopped && reason == Some("creation_cancellation_unavailable") {
        reason = None;
    }
    let uncertain_send = !absent
        && run.steps[1].attempted_at.is_some()
        && (reason == Some("creation_cancellation_unavailable")
            || (!c.credential_retry
                && (reason == Some("expired") || (!run.complete && c.operation.is_none()))));
    let check_first = status != "ready"
        && ((agent.is_some() && run.complete)
            || matches!(evidence, worker::Evidence::Allocated(_))
            || (stopped && own_slot.is_some())
            || slot_reason.is_some()
            || uncertain_send);
    let permission = match reason {
        Some("cma_permission_absent" | LINK_ENDED) => "none",
        Some(AGENT_DELETED) if c.spent.is_none() && c.grant.is_none() => "none",
        Some(AGENT_DELETED | LINK_CHANGED | "cma_permission_unknown") => "unknown",
        _ if c.grant.is_some() => "granted",
        _ if c.spent.is_some() => "unknown",
        _ => "none",
    };
    // A newer mapping has one public explanation. Only the ended state
    // proves that the same agent no longer has access through this link.
    let reason = if reason == Some(LINK_ENDED) {
        Some(LINK_CHANGED)
    } else {
        reason
    };
    let expiry = c.expiry.as_ref().filter(|_| permission == "granted");
    Ok(
        json!({"job":h.id,"workspace":c.workspace,"name":payload["form"]["name"],"revision":run.epoch,"status":status,
        "step":step.kind,"phase":c.phase,"started_at":h.created_at,"elapsed_seconds":(end-h.created_at).num_seconds().max(0),
        "poll_after_seconds":poll,"can_cancel":!run.complete && c.spent.is_none() && c.grant.is_none(),"action":c.action,
        "reason":reason,"slot_reason":slot_reason,"check_first":check_first,"login_url":login,"agent_id":agent,"registration_id":run.steps[3].result,
        "permission":permission,"expires_at":expiry}),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Jobs {
    workspace: Option<WorkspaceId>,
    cursor: Option<String>,
    open: Option<bool>,
}

fn open_filter(owner: &str) -> Document {
    doc! {"user_id":owner,"phase":PHASE,"creation.complete":false,"creation.stopped":{"$ne":true}}
}

pub(crate) async fn jobs(state: &AppState, p: Person, q: Jobs) -> Result<Value> {
    p.revalidate(state).await?;
    let owner = p.user.to_string();
    let open = q.open == Some(true);
    let mut filter = match (open, q.workspace) {
        (true, None) if q.cursor.is_none() => open_filter(&owner),
        (false, Some(ws)) => {
            doc! {"user_id":&owner,"phase":PHASE,"cma.workspace":ws.as_str(),"expires_at":{"$gt":bson::DateTime::now()}}
        }
        _ => return Err(Error::Invalid),
    };
    if let Some(cursor) = q.cursor {
        let h = load(state, p, &cursor).await?;
        let t = bson::DateTime::from_chrono(h.created_at);
        filter.insert(
            "$or",
            bson::bson!([{"created_at":{"$lt":t}},{"created_at":t,"_id":{"$lt":cursor}}]),
        );
    }
    let rows: Vec<_> = state
        .db
        .collection::<Proposal>(COLLECTION_NAME)
        .find(filter)
        .sort(doc! {"created_at":-1,"_id":-1})
        .limit(if open { 0 } else { 21 })
        .await?
        .try_collect()
        .await?;
    let mut items = vec![];
    for row in rows.iter().take(if open { rows.len() } else { 20 }) {
        let (_, payload) = store::open(state, row, 1).await?;
        let view = describe(state, row, &payload).await?;
        let mut item = json!({"job":row.id,"name":view["name"],"status":view["status"],"started_at":row.created_at});
        if open {
            item["workspace"] = view["workspace"].clone();
            item["workspace_name"] = payload["facts"]["name"].clone();
            item["can_cancel"] = view["can_cancel"].clone();
        } else {
            item["check_first"] = view["check_first"].clone();
        }
        items.push(item);
    }
    if open {
        return Ok(json!({"limit":MAX_OPEN_CREATIONS,"jobs":items}));
    }
    Ok(json!({"jobs":items,"next_cursor":(rows.len()>20).then(||&rows[19].id)}))
}

pub(crate) async fn open_review(state: &AppState, p: Person, id: &str) -> Result<Value> {
    let h = load(state, p, id).await?;
    consent::present(state, p, &h, true).await
}

pub(crate) async fn get(state: &AppState, p: Person, id: &str, cancel: bool) -> Result<Value> {
    let mut h = load(state, p, id).await?;
    if cancel {
        worker::cancel(state, p, &h).await?;
        h = load(state, p, id).await?;
    }
    consent::present(state, p, &h, false).await
}
