//! A private, signed form. Only this sealed proposal phase may dispatch agent creation.
use super::super::schema;
use super::*;
use crate::models::workspace_proposal::{CmaSetup, Creation};
use crate::services::{assistant_cma_sandbox_service as sandboxes, assistant_team_service as team};
use apply::Ticket;
use links::Context;
use reqwest::StatusCode;
use serde::Serialize;

mod permission;
mod worker;
pub(crate) use permission::{Accept, Permit, review};
pub(in crate::services::assistant_workspaces::setup) use worker::drive;
#[cfg(test)]
mod tests;

pub(crate) const PHASE: &str = "cma_create";
pub(crate) const READY: &str = "assistant:workspace-cma-agent-create-v1";
pub(crate) const SLOT: &str = "cma_sandbox_account_slot_occupied";
const PARENT: &str = "cma_parent_unavailable";
const LIMIT: &str = "sandbox_limit_reached";
const SIGN_IN: &str = "sandbox_credential_setup_required";
const REVIEW: &str = "permission_review_required";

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
            || !schema::visible_name(&self.name, 120)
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

async fn choices(
    state: &AppState,
    p: Person,
    ctx: &Context<'_>,
    facts: &Value,
    connects: bool,
    sandbox: Option<&str>,
    own_key: Option<&str>,
) -> Result<Value> {
    let mut out = json!({"workspace":facts["workspace"],"workspace_name":facts["name"],"payer":"self","connects":connects});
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
        let owner = p.user.to_string();
        let mut filter = sandboxes::created_filter(&owner);
        filter.insert("occupies_account_slot", true);
        if let Some(key) = own_key {
            filter.insert("idempotency_key", doc! {"$ne":key});
        }
        let used = state
            .db
            .collection::<Document>(crate::models::assistant_cma_sandbox::COLLECTION_NAME)
            .count_documents(filter)
            .await?;
        let enabled = flags::personal_flag_enabled(
            &state.db,
            &owner,
            flags::ASSISTANT_CMA_SANDBOXES_FLAG_KEY,
        )
        .await?;
        let quota = quota(&ctx.links.quota().await.unwrap_or_default());
        let block = if !enabled {
            Some("cma_not_available")
        } else if used > 0 {
            Some(SLOT)
        } else if let Some(q) = &quota {
            (q["free"] == 0).then_some(LIMIT)
        } else {
            Some("cma_quota_unavailable")
        };
        out["slot"] = json!({"used":used,"limit":1});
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
    Ok(out)
}

async fn check_choice(
    state: &AppState,
    p: Person,
    ctx: &Context<'_>,
    facts: &Value,
    form: &Form,
    key: Option<&str>,
) -> Result<()> {
    let sandbox = match &form.parent {
        Parent::Workspace { sandbox_id, .. } => Some(sandbox_id.as_str()),
        _ => None,
    };
    let out = choices(state, p, ctx, facts, form.connects, sandbox, key).await?;
    let mut matches = out["choices"]
        .as_array()
        .ok_or(Error::Unavailable)?
        .iter()
        .filter(|v| v["parent"] == json!(form.parent));
    let selected = matches
        .next()
        .ok_or(Error::Reason(StatusCode::CONFLICT, PARENT))?;
    for reason in [
        SLOT,
        LIMIT,
        PARENT,
        "cma_not_available",
        "cma_quota_unavailable",
    ] {
        if selected["blocked_by"][0] == reason {
            let status = if matches!(reason, SLOT | LIMIT | PARENT) {
                StatusCode::CONFLICT
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            };
            return Err(Error::Reason(status, reason));
        }
    }
    if matches.next().is_some() || selected["review"] != form.review {
        return Err(Error::Changed);
    }
    Ok(())
}

pub(crate) async fn options(state: &AppState, p: Person, q: Query, places: bool) -> Result<Value> {
    if places != q.sandbox.is_some() || places && q.cursor.is_some() {
        return Err(Error::Invalid);
    }
    gate(state, p).await?;
    let (ctx, facts, connects) = Context::destination(state, &Session(p), &q.workspace).await?;
    let mut out = choices(state, p, &ctx, &facts, connects, q.sandbox.as_deref(), None).await?;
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
) -> Result<(bool, Value)> {
    p.revalidate(state).await?;
    let key = Uuid::parse_str(key).map_err(|_| Error::Invalid)?;
    let body = canonical_digest(&json!(form));
    let owner = p.user.to_string();
    let receipt_id = canonical_digest(&json!([PHASE, owner, key]));
    let db = &transaction_service::durable_database(&state.db);
    let lookup = doc! {"_id":&receipt_id,"user_id":&owner,"phase":"proposal"};
    let rows = db.collection::<Proposal>(COLLECTION_NAME);
    let existing = rows.find_one(lookup.clone()).await?;
    let mut accepted = false;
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
        check_choice(state, p, &ctx, &facts, &form, None).await?;
        let bot = team::ensure_nyxbot(db, &owner).await?;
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
            workspace: form.workspace.as_str().into(),
            ..Default::default()
        });
        head.creation = Some(apply::steps_for(&head, &Plan::default(), p, false, nonce));
        let title = format!("New agent: {}", form.name);
        let input = (
            state, db, p, &lookup, &head, &version, &receipt, &bot, &title,
        );
        let (created, r) = transaction_service::run_db_only(
            db,
            &input,
            |tx, &(state, db, p, lookup, h, v, r, bot, title)| {
                Box::pin(async move {
                    store::recheck(tx, db, &h.user_id, Actor::Human(p)).await?;
                    let rows = db.collection::<Proposal>(COLLECTION_NAME);
                    if let Some(saved) = rows.find_one(lookup.clone()).session(&mut *tx).await? {
                        return Ok((false, saved));
                    }
                    Box::pin(plans::chat(state, tx, h, bot, title, "")).await?;
                    rows.insert_many([h, v, r]).session(&mut *tx).await?;
                    store::audit_plan(tx, db, None, h, "workspace_cma_create").await?;
                    Ok((true, r.clone()))
                })
            },
        )
        .await?;
        accepted = created;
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
    if accepted {
        apply::kick(state, id);
    }
    Ok((accepted, progress(state, &job).await?))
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
    let login = if c.action.as_deref() == Some("sign_in") {
        let (deployment, url) =
            crate::services::assistant_cma_gateway::credential_setup_deployment(
                &state.db, &h.user_id,
            )
            .await
            .ok_or(Error::Unavailable)?;
        (payload["facts"]["deployment"] == deployment).then_some(url)
    } else {
        None
    };
    let poll = (!run.complete && c.action.as_deref() != Some("review"))
        .then_some(step.retry.as_ref().map_or(3, |r| r.delay_seconds));
    let end = c.finished.map(|v| v.to_chrono()).unwrap_or_else(Utc::now);
    let permission = if c.grant.is_some() {
        "granted"
    } else if c.spent.is_some() {
        "unknown"
    } else {
        "none"
    };
    Ok(
        json!({"job":h.id,"workspace":c.workspace,"name":payload["form"]["name"],"revision":run.epoch,"status":status,
        "step":step.kind,"phase":c.phase,"started_at":h.created_at,"elapsed_seconds":(end-h.created_at).num_seconds().max(0),
        "poll_after_seconds":poll,"can_cancel":!run.complete && c.spent.is_none() && c.grant.is_none(),"action":c.action,
        "reason":step.reason,"login_url":login,"agent_id":run.steps[1].result,"registration_id":run.steps[3].result,
        "permission":permission,"expires_at":c.expiry}),
    )
}

pub(crate) async fn jobs(state: &AppState, p: Person, q: Query) -> Result<Value> {
    p.revalidate(state).await?;
    if q.sandbox.is_some() {
        return Err(Error::Invalid);
    }
    let mut filter = doc! {"user_id":p.user.to_string(),"phase":PHASE,"cma.workspace":q.workspace.as_str(),"expires_at":{"$gt":bson::DateTime::now()}};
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
        .limit(21)
        .await?
        .try_collect()
        .await?;
    let mut items = vec![];
    for row in rows.iter().take(20) {
        let view = progress(state, row).await?;
        items.push(json!({"job":row.id,"name":view["name"],"status":view["status"],"started_at":row.created_at}));
    }
    Ok(json!({"jobs":items,"next_cursor":(rows.len()>20).then(||&rows[19].id)}))
}

pub(crate) async fn get(state: &AppState, p: Person, id: &str, cancel: bool) -> Result<Value> {
    let mut h = load(state, p, id).await?;
    if cancel {
        worker::cancel(state, p, &h).await?;
        h = load(state, p, id).await?;
    }
    progress(state, &h).await
}
