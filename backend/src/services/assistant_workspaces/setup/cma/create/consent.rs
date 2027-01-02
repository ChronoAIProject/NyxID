//! An app grant is independent of the workspace launch permission.
use super::*;
pub(super) use crate::services::oauth_app_consent::cma::{Lookup, Plan};
use crate::services::{
    assistant_cma_gateway::workspace::Links,
    audit_service::AuditActor,
    oauth_app_consent::{Browser, cma},
};

pub(super) fn browser(p: Person) -> Browser {
    Browser {
        user: p.user,
        sid: p.sid,
    }
}
pub(super) fn actor(p: Person) -> AuditActor {
    AuditActor {
        user_id: p.user.to_string(),
        ip_address: None,
        user_agent: None,
        api_key_id: None,
        api_key_name: None,
    }
}
pub(super) fn error(e: AppError) -> Error {
    match e {
        AppError::Conflict(_) => Error::Changed,
        other => other.into(),
    }
}

async fn app(state: &AppState, owner: &str, links: &Links<'_>) -> Result<Option<(String, String)>> {
    let catalog = links
        .gateway
        .service_id(owner)
        .await
        .map_err(|_| Error::Unavailable)?;
    let client = cma::registration(&state.db, &catalog)
        .await
        .map_err(error)?;
    Ok(client.map(|client| (catalog, client)))
}

async fn resolve(
    lookup: Lookup<'_>,
    links: &Links<'_>,
    catalog: String,
    client: String,
) -> Result<(Value, Plan)> {
    let raw = links.quota().await?;
    links
        .gateway
        .verify_creation_deployment(&lookup.owner(), &catalog, &links.deployment)
        .await
        .map_err(|_| Error::Unavailable)?;
    let plan = Plan::resolve(lookup, catalog, client, &links.deployment, &raw)
        .await
        .map_err(error)?;
    Ok((raw, plan))
}

pub(super) async fn requirements(
    state: &AppState,
    lookup: Lookup<'_>,
    links: &Links<'_>,
    include_quota: bool,
) -> Result<(Value, Option<Plan>)> {
    let owner = lookup.owner();
    if let Some((catalog, client)) = app(state, &owner, links).await?
        && !cma::unrestricted(&state.db, &owner, &client).await?
    {
        let (raw, plan) = resolve(lookup, links, catalog, client).await?;
        return Ok((raw, Some(plan)));
    }
    let raw = if include_quota {
        links.quota().await.unwrap_or_default()
    } else {
        Value::Null
    };
    Ok((raw, None))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Dispatch {
    Wait,
    Ordinary,
    CallerEnabled,
}

/// Use the same registration for dispatch and for interpreting a synchronous
/// refusal. A second lookup after the POST could lose the wait on a read error.
pub(super) async fn dispatch(
    state: &AppState,
    p: Person,
    links: &Links<'_>,
    c: &CmaSetup,
) -> Result<Dispatch> {
    use Dispatch::*;
    let owner = p.user.to_string();
    let (catalog, client) = match app(state, &owner, links).await {
        Ok(Some(app)) => app,
        Ok(None) => return Ok(Ordinary),
        Err(Error::Changed) => return Ok(Wait),
        Err(e) => return Err(e),
    };
    // A credential refusal before admission can be retried with exactly
    // the same request while the owner signs in, without changing the grant.
    if c.action.as_deref() == Some("sign_in") && c.consent_stamp.is_none() && c.credential_retry {
        return Ok(CallerEnabled);
    }
    let ready = if let Some(stamp) = &c.consent_stamp {
        match resolve(Lookup::Existing(&state.db, &owner), links, catalog, client).await {
            Ok((_, plan)) => *stamp == plan.stamp && plan.covered(&state.db, &owner).await?,
            Err(Error::Changed) => false,
            Err(e) => return Err(e),
        }
    } else {
        cma::unrestricted(&state.db, &owner, &client).await?
    };
    Ok(if ready { CallerEnabled } else { Wait })
}

async fn waiting(
    state: &AppState,
    p: Person,
    h: &Proposal,
    preparing: bool,
) -> Result<Option<(Plan, String)>> {
    let (run, c) = parts(h)?;
    if run.complete || run.stopped || c.action.as_deref() != Some("sign_in") {
        return Err(Error::Conflict);
    }
    let (_, payload) = store::open(state, h, 1).await?;
    let links = Links::setup(state, &Session(p)).await?;
    if payload["facts"]["deployment"] != links.deployment {
        return Err(Error::Changed);
    }
    let owner = p.user.to_string();
    let Some((catalog, client)) = app(state, &owner, &links).await? else {
        return Ok(None);
    };
    let lookup = if preparing {
        Lookup::Review(state, browser(p))
    } else {
        Lookup::Existing(&state.db, &owner)
    };
    let (_, plan) = resolve(lookup, &links, catalog, client).await?;
    Ok(Some((
        plan,
        canonical_digest(&json!([
            "waiting",
            h.id,
            h.digest,
            h.generation,
            c.operation,
            payload["form"]["parent"]
        ])),
    )))
}

fn offers_sign_in(job: &CmaSetup) -> bool {
    job.consent_stamp.is_none()
}

/// The reservation and its journal share the workspace step key. Check
/// that generation even if the worker hasn't saved the operation ID yet.
pub(crate) async fn sandbox_sign_in_allowed(
    db: &Database,
    owner: &str,
    key: &str,
    generation: i64,
) -> AppResult<bool> {
    #[derive(Deserialize)]
    struct Job {
        cma: CmaSetup,
    }
    let job = transaction_service::durable_database(db)
        .collection::<Job>(COLLECTION_NAME)
        .find_one(doc! {
            "user_id":owner, "phase":PHASE, "creation.steps.1.key":key,
            "cma.sandbox_generation":generation,
        })
        .projection(doc! {"_id":0, "cma.workspace":1, "cma.consent_stamp":1})
        .await?;
    Ok(job.is_none_or(|job| offers_sign_in(&job.cma)))
}

pub(super) async fn present(
    state: &AppState,
    p: Person,
    h: &Proposal,
    preparing: bool,
) -> Result<Value> {
    let mut view = progress(state, h).await?;
    if view["status"] == "waiting" && view["action"] == "sign_in" {
        // Once approved, keep polling the same job even if registration
        // changes or the review is temporarily unavailable.
        if !offers_sign_in(parts(h)?.1) {
            view["login_url"] = Value::Null;
            view["action"] = json!("allow");
        }
        if let Ok(Some((plan, parent))) = waiting(state, p, h, preparing).await
            && let Ok(review) = plan.review(state, browser(p), &parent).await
        {
            view["consent"] = json!(review);
            view["action"] = json!("allow");
        }
    }
    Ok(view)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Allow {
    review: String,
}

pub(crate) async fn allow(
    state: &AppState,
    p: Person,
    id: &str,
    body: Allow,
) -> Result<(Value, Press)> {
    gate(state, p).await?;
    let h = load(state, p, id).await?;
    let (plan, parent) = waiting(state, p, &h, false).await?.ok_or(Error::Changed)?;
    let approval = plan
        .verify(state, browser(p), &parent, &body.review)
        .map_err(error)?;
    let (run, c) = parts(&h)?;
    let mut filter = apply::identity(&h);
    filter.extend(
        doc! {"creation.epoch":run.epoch,"creation.stopped":{"$ne":true},"cma.action":"sign_in",
        "cma.operation":&c.operation,"created_at":{"$gt":apply::later(-86400)}},
    );
    let update = doc! {"$set":{"creation.session_id":p.sid.to_string(),"creation.due_at":bson::DateTime::now(),
    "cma.consent_stamp":plan.stamp,"creation.steps.1.reason":null,"cma.action":null},"$inc":{"creation.epoch":1_i64}};
    let db = &transaction_service::durable_database(&state.db);
    transaction_service::run_db_only(
        db,
        &(db, &approval, p, &filter, &update),
        |tx, &(db, approval, p, filter, update)| {
            Box::pin(async move {
                store::recheck(tx, db, &p.user.to_string(), Actor::Human(p)).await?;
                approval.commit(db, tx, &actor(p)).await?;
                if db
                    .collection::<Proposal>(COLLECTION_NAME)
                    .update_one(filter.clone(), update.clone())
                    .session(&mut *tx)
                    .await?
                    .matched_count
                    != 1
                {
                    return Err(crate::services::consent_service::grant_changed());
                }
                Ok(())
            })
        },
    )
    .await
    .map_err(error)?;
    apply::kick(state, id);
    Ok((get(state, p, id, false).await?, approval.after_press()))
}
