//! The only worker permission is for the agent in this job's creation receipt.
use super::*;
use crate::services::assistant_cma_gateway::workspace::{Grant, Share, State};
use chrono::DateTime;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Accept {
    review: String,
    duration_days: Option<i64>,
}

struct Snapshot<'a> {
    ctx: Context<'a>,
    facts: Value,
    view: Value,
    share: Option<Share>,
    grant: Option<Grant>,
    review: String,
}

// After dispatch, find the saved share even when it no longer points to
// this agent. Only a complete inventory can prove a version change.
async fn pinned_share(
    ctx: &Context<'_>,
    run: &Creation,
    c: &CmaSetup,
    agent: &str,
) -> Result<Share> {
    let (id, version) = match &c.spent {
        Some(spent) => (spent.get_str("share").ok(), spent.get_i64("version").ok()),
        None => (run.steps[2].result.as_deref(), c.grant_version),
    };
    let (Some(id), Some(version @ 1..)) = (id, version) else {
        return Err(Error::Unavailable);
    };
    let rows = ctx.links.shares(&c.workspace).await?;
    if rows.iter().any(|s| {
        s.share_id != id
            && (s.current_agent_id == agent || s.agent_lineage.iter().any(|a| a == agent))
    }) {
        return Err(Error::Unavailable);
    }
    let mut matches = rows.into_iter().filter(|s| s.share_id == id);
    let share = matches.next().ok_or(Error::Unavailable)?;
    if matches.next().is_some() || share.state == State::Unknown {
        return Err(Error::Unavailable);
    }
    let same_agent = share.current_agent_id == agent;
    if share.mapping_version > version as u64 {
        let reason = if same_agent && matches!(share.state, State::Cancelled | State::Closed) {
            LINK_ENDED
        } else {
            LINK_CHANGED
        };
        return Err(Error::Reason(StatusCode::CONFLICT, reason));
    }
    if share.mapping_version != version as u64 || !same_agent || share.state != State::Active {
        return Err(Error::Unavailable);
    }
    Ok(share)
}

async fn snapshot<'a>(
    state: &'a AppState,
    p: Person,
    h: &Proposal,
    form: &'a Form,
    original: &Value,
) -> Result<Snapshot<'a>> {
    let (run, c) = parts(h)?;
    let (ctx, facts, connects) = Context::destination(state, &Session(p), &form.workspace).await?;
    if matches!(form.parent, Parent::New {})
        && !flags::personal_flag_enabled(
            &state.db,
            &h.user_id,
            flags::ASSISTANT_CMA_SANDBOXES_FLAG_KEY,
        )
        .await?
    {
        return Err(Error::Missing);
    }
    if !same_identity(&facts, original) {
        return Err(Error::Unavailable);
    }
    if connects && run.steps[0].result.is_some() {
        return Err(Error::Changed);
    }
    let mut view = json!({"session_only":false,"owner":facts["owner"],"role":facts["role"],"place":null,"workspace":form.workspace,"workspace_name":facts["name"],"payer":"self","access":"owner",
        "agent_id":null,"name":form.name,"preset":form.preset,"duration_days":form.duration_days,
        "connects":connects,"active_until":null,"can_confirm":true});
    let mut share = None;
    let mut grant = None;
    let mut review = String::new();
    if let Some(id) = &run.steps[1].result {
        if c.operation.is_none() || run.steps[0].result.as_deref() != Some(form.workspace.as_str())
        {
            return Err(Error::Changed);
        }
        let agent = ctx.links.agent(id).await;
        if agent.as_ref().is_ok_and(worker::deleted) {
            return Err(Error::Reason(StatusCode::CONFLICT, AGENT_DELETED));
        }
        if c.spent.is_some() || c.grant.is_some() {
            // A missing agent alone proves nothing. Its share may have closed.
            share = Some(pinned_share(&ctx, run, c, id).await?);
        }
        let agent = agent?;
        if c.parent.as_ref() != Some(&worker::parent(&agent))
            || !worker::parent_matches(form, &h.user_id, id, &agent)
            || agent.status == "unknown"
        {
            return Err(Error::Changed);
        }
        view["place"] = json!(agent.workspace_id);
        view["agent_id"] = json!(id);
        view["name"] = json!(agent.name.as_deref().ok_or(Error::Changed)?);
        view["preset"] = json!(links::preset(&agent).ok_or(Error::Changed)?);
        if let Some(saved) = &share {
            grant = ctx.links.latest(saved).await?;
        } else {
            (share, grant, review) = ctx.current(id).await?;
        }
        if let (Some(s), Some(g)) = (&share, &grant)
            && g.permits_start(s)
            && g.expires_at > Utc::now()
        {
            view["active_until"] = json!(g.expires_at);
        }
        view["can_confirm"] = json!(
            share.as_ref().is_none_or(|s| s.state == State::Active)
                && (grant.is_none() || !view["active_until"].is_null())
        );
    }
    view["review"] = json!(canonical_digest(&json!([h.id, p.sid, facts, review, view])));
    Ok(Snapshot {
        ctx,
        facts,
        view,
        share,
        grant,
        review,
    })
}

pub(crate) async fn review(
    state: &AppState,
    p: Person,
    id: &str,
    accept: Option<Accept>,
) -> Result<Value> {
    gate(state, p).await?;
    let h = load(state, p, id).await?;
    let (run, c) = parts(&h)?;
    if c.action.as_deref() != Some("review") || run.complete {
        return Err(Error::Conflict);
    }
    let mut filter = apply::identity(&h);
    filter.extend(doc!{"creation.epoch":run.epoch,"cma.action":"review","created_at":{"$gt":apply::later(-86400)}});
    let slot = run
        .steps
        .iter()
        .position(|s| s.result.is_none())
        .ok_or(Error::Conflict)?;
    let mut set = doc! {"cma.action":null,"creation.due_at":bson::DateTime::now(),"creation.session_id":p.sid.to_string(),format!("creation.steps.{slot}.reason"):null};
    if c.spent.is_some() || c.grant.is_some() {
        // Only rebind the session. A lost answer, changed share or new login
        // cannot reset the spend or prolong the permission.
        let token = canonical_digest(&json!([
            h.user_id, h.id, run.epoch, p.sid, c.spent, c.grant, c.expiry
        ]));
        let Some(accept) = accept else {
            return Ok(json!({"workspace":c.workspace,"session_only":true,"review":token}));
        };
        if accept.review != token || accept.duration_days.is_some() {
            return Err(Error::Changed);
        }
        filter.extend(doc! {"cma.spent":&c.spent,"cma.grant":&c.grant,"cma.expiry":&c.expiry});
    } else {
        let (_, payload) = store::open(state, &h, 1).await?;
        let form: Form =
            serde_json::from_value(payload["form"].clone()).map_err(|_| Error::Changed)?;
        filter.extend(doc! {"cma.spent":null,"cma.grant":null});
        let Snapshot {
            ctx,
            facts,
            mut view,
            ..
        } = match snapshot(state, p, &h, &form, &payload["facts"]).await {
            Err(error @ Error::Reason(_, AGENT_DELETED)) => {
                worker::end_deleted_review(state, p, &h, filter, slot).await?;
                return Err(error);
            }
            other => other?,
        };
        let choice = if run.steps[1].attempted_at.is_none() && c.operation.is_none() {
            let (choice, _) =
                current_choice(state, p, &ctx, &facts, &form, Some(&run.steps[1].key)).await?;
            view["place"] = choice["label"].clone();
            Some(choice["review"].as_str().ok_or(Error::Changed)?.to_owned())
        } else {
            None
        };
        let digest = view["review"].take();
        view["review"] = json!(canonical_digest(&json!([digest, run.epoch, choice, view])));
        let Some(accept) = accept else {
            return Ok(view);
        };
        if view["can_confirm"] != true
            || view["review"] != accept.review
            || accept.duration_days != view["active_until"].is_null().then_some(form.duration_days)
        {
            return Err(Error::Changed);
        }
        // Only a review of an existing agent can acknowledge a particular
        // share. Earlier approvals bind the form, destination and chosen place.
        let agent_review = run.steps[1]
            .result
            .as_ref()
            .map(|_| digest.as_str().ok_or(Error::Changed))
            .transpose()?;
        set.extend(doc!{"approved_at":bson::DateTime::now(),"cma.review":agent_review,
            "cma.reviewed_facts":canonical_digest(&facts),"cma.reviewed_connects":view["connects"].as_bool(),"cma.reviewed_choice":choice});
    }
    let saved = transaction_service::durable_database(&state.db)
        .collection::<Proposal>(COLLECTION_NAME)
        .update_one(filter, doc! {"$set":set,"$inc":{"creation.epoch":1_i64}})
        .await?;
    if saved.matched_count != 1 {
        return Err(Error::Conflict);
    }
    apply::kick(state, id);
    get(state, p, id, false).await
}

pub(crate) struct Permit<'a> {
    state: &'a AppState,
    p: Person,
    h: &'a Proposal,
    form: &'a Form,
    facts: &'a Value,
    view: &'a Value,
    pub(crate) ticket: &'a Ticket,
}

pub(super) fn expiry(
    confirmed: DateTime<Utc>,
    now: DateTime<Utc>,
    days: i64,
) -> Option<DateTime<Utc>> {
    (now >= confirmed && now < confirmed + chrono::Duration::minutes(30))
        .then(|| now.trunc_subsecs(0) + chrono::Duration::days(days))
}

impl Permit<'_> {
    pub(crate) async fn spend(&self, share: &Share, review: &str) -> Result<DateTime<Utc>> {
        let (state, h, p) = (self.state, self.h, self.p);
        let now = snapshot(state, p, h, self.form, self.facts).await?;
        let exact = now.share.ok_or(Error::Changed)?;
        if now.facts != *self.facts
            || now.view["name"] != self.view["name"]
            || now.view["preset"] != self.view["preset"]
            || now.grant.is_some()
            || exact.share_id != share.share_id
            || exact.mapping_version != share.mapping_version
            || exact.state != State::Active
            || now.view["agent_id"] != share.current_agent_id
        {
            return Err(Error::Changed);
        }
        gate(state, p).await?;
        let input = (self, share, review);
        transaction_service::run_db_only(&state.db, &input, |tx, &(a, s, review)| {
            Box::pin(async move {
                let db = &a.state.db;
                store::recheck(tx, db, &a.h.user_id, Actor::Human(a.p)).await?;
                let err = || AppError::Conflict("Permission changed".into());
                let confirmed = a.h.approved_at.ok_or_else(err)?;
                let at = Utc::now();
                let until = expiry(confirmed, at, a.form.duration_days).ok_or_else(err)?;
                let mut filter = a.ticket.live();
                let Some(saved) = &a.h.cma else { return Err(err()) };
                filter.extend(doc! {"cma.spent":null,"cma.action":null,"cma.operation":&saved.operation,
                "cma.parent":&saved.parent,"creation.steps.1.result":&s.current_agent_id,
                "approved_at":{"$gt":apply::later(-1800),"$eq":bson::DateTime::from_chrono(confirmed)}});
                let spent = doc! {"share":&s.share_id,"version":s.mapping_version as i64,"review":review,
                "previous":null,"at":bson::DateTime::from_chrono(at),"until":bson::DateTime::from_chrono(until)};
                if db
                    .collection::<Proposal>(COLLECTION_NAME)
                    .update_one(filter, doc! {"$set":{"cma.spent":spent}})
                    .session(tx)
                    .await?
                    .matched_count
                    != 1
                {
                    return Err(err());
                }
                Ok(until)
            })
        })
        .await
        .map_err(|e| match e {
            AppError::Conflict(_) => Error::Changed,
            _ => e.into(),
        })
    }
}

pub(super) fn absence_final(spent: &Document, now: bson::DateTime) -> bool {
    spent
        .get_datetime("at")
        .is_ok_and(|at| now.timestamp_millis().saturating_sub(at.timestamp_millis()) >= 120_000)
}

fn recovered(spent: &Document, s: &Share, g: &Grant) -> bool {
    spent.get_str("share").ok() == Some(s.share_id.as_str())
        && spent.get_i64("version").ok() == Some(s.mapping_version as i64)
        && spent
            .get_datetime("until")
            .is_ok_and(|t| t.to_chrono() == g.expires_at)
        && g.permits_start(s)
}

pub(super) async fn execute(
    state: &AppState,
    p: Person,
    h: &Proposal,
    form: &Form,
    original: &Value,
    ticket: &Ticket,
    set: &mut Document,
) -> Result<Option<String>> {
    let (run, c) = parts(h)?;
    let id = run.steps[1].result.as_ref().ok_or(Error::Changed)?;
    let Snapshot {
        ctx,
        facts,
        view,
        share,
        grant,
        review,
    } = snapshot(state, p, h, form, original).await?;
    if (c.spent.is_some() || c.grant.is_some())
        && let Some(s) = &share
        && grant.as_ref().is_none_or(|g| g.ended_for(s))
    {
        // CMA may still be committing a request whose reply timed out.
        if c.spent
            .as_ref()
            .is_some_and(|spent| !absence_final(spent, bson::DateTime::now()))
        {
            if c.grant.is_some() {
                set.insert("creation.steps.3.reason", "cma_permission_unknown");
            }
            return Err(Error::Unavailable);
        }
        return Err(Error::Reason(StatusCode::CONFLICT, "cma_permission_absent"));
    }
    let (share_id, grant_id, until, version) = if let (Some(s), Some(g)) = (&share, &grant) {
        if view["active_until"].is_null() {
            return Err(Error::Changed);
        }
        if let Some(saved) = &c.grant {
            if saved != &g.grant_id
                || run.steps[2].result.as_ref() != Some(&s.share_id)
                || c.grant_version
                    .is_some_and(|v| v != s.mapping_version as i64)
                || json!(c.expiry) != json!(g.expires_at)
                || c.spent
                    .as_ref()
                    .is_some_and(|spent| !recovered(spent, s, g))
            {
                return Err(Error::Changed);
            }
            return ctx.registration(&s.share_id).await.map(Some);
        }
        if let Some(spent) = &c.spent {
            if !recovered(spent, s, g) {
                return Err(Error::Changed);
            }
            links::remember(&state.db, &h.user_id, &s.share_id, g, Some(&h.id)).await?;
        } else if c
            .review
            .as_ref()
            .is_none_or(|v| view["review"] != v.as_str())
        {
            return Err(Error::Changed);
        }
        (
            s.share_id.clone(),
            g.grant_id.clone(),
            json!(g.expires_at),
            s.mapping_version as i64,
        )
    } else {
        if c.spent.is_some() || c.grant.is_some() {
            return Err(Error::Changed);
        }
        let approved = match &c.review {
            None => {
                (c.reviewed_facts.is_some() || h.approved_at.is_some_and(|t| t <= h.created_at))
                    && reviewed(c, &facts, original)
                    && view["preset"] == json!(form.preset)
                    && view["name"] == form.name
                    && share.is_none()
            }
            Some(digest) => view["review"] == digest.as_str(),
        };
        if !approved
            || expiry(
                h.approved_at.ok_or(Error::Changed)?,
                Utc::now(),
                form.duration_days,
            )
            .is_none()
        {
            return Err(Error::Changed);
        }
        let permit = Permit {
            state,
            p,
            h,
            form,
            facts: &facts,
            view: &view,
            ticket,
        };
        let decision = links::Decision::Link {
            workspace: form.workspace.clone(),
            agent: id.clone(),
            review,
            preset: serde_json::from_value(view["preset"].clone()).map_err(|_| Error::Changed)?,
            expires_at: Utc::now() + chrono::Duration::days(form.duration_days),
        };
        let reply = links::change_from(
            state,
            links::Caller::Setup(Box::new(ctx), &permit),
            decision,
            Some(&h.id),
        )
        .await?;
        (
            reply["share"]["share_id"]
                .as_str()
                .ok_or(Error::Unavailable)?
                .into(),
            reply["grant"]["grant_id"]
                .as_str()
                .ok_or(Error::Unavailable)?
                .into(),
            reply["grant"]["expires_at"].clone(),
            reply["share"]["mapping_version"]
                .as_i64()
                .ok_or(Error::Unavailable)?,
        )
    };
    set.extend(doc! {"cma.grant":grant_id,"cma.grant_version":version,"cma.expiry":until.as_str().ok_or(Error::Unavailable)?});
    Ok(Some(share_id))
}
