//! One persisted job per explicit Create. A worker owns one bounded step at
//! a time. Earlier approvals have neither a job nor a way to acquire one.
use super::{schema::Kind, *};
use crate::services::job_health::mongo::DbJob;
use crate::{
    models::workspace_proposal::{COLLECTION_NAME, Creation, Proposal, Step, StepRetry},
    services::{
        assistant_continuation::canonical_digest, assistant_team_service, transaction_service,
    },
};
use mongodb::{ClientSession, options::ReturnDocument};
use std::time::Duration;

mod local;
use super::super::operations::provision;
pub(crate) use local::Specialist;

const LEASE: i64 = 120;
const WAIT: &str = "publishing";

fn step_key(head: &Proposal, nonce: &str, kind: &str, index: Option<i32>) -> String {
    let digest = canonical_digest(&json!([
        head.id,
        head.generation,
        head.digest,
        nonce,
        kind,
        index
    ]));
    Uuid::parse_str(&digest[..32])
        .expect("canonical hex digest")
        .to_string()
}

pub(super) fn prepare(head: &Proposal, plan: &Plan, person: Person, start_goal: bool) -> Creation {
    // An owner or observer with a copy of the review cannot pre-mark an
    // existing resource as the result of a future, still unapproved job.
    steps_for(head, plan, person, start_goal, Uuid::new_v4().to_string())
}

pub(super) fn steps_for(
    head: &Proposal,
    plan: &Plan,
    person: Person,
    start_goal: bool,
    nonce: String,
) -> Creation {
    let mut steps = Vec::new();
    let mut add = |kind: &str, index: Option<i32>| {
        steps.push(Step {
            kind: kind.into(),
            index,
            key: step_key(head, &nonce, kind, index),
            attempted_at: None,
            appointment_refused_epoch: None,
            send_external_id: false,
            retry: None,
            revision: None,
            result: None,
            reason: None,
        })
    };
    add("workspace", None);
    if head.phase == cma::create::PHASE {
        add("cma_agent", Some(0));
    }
    let personal = plan.agents.iter().enumerate().filter(|(_, a)| {
        !a.open
            && matches!(
                a.kind,
                Kind::Nyxbot | Kind::Specialist | Kind::NewSpecialist
            )
    });
    if personal.clone().next().is_some() {
        add("connection", None);
    }
    for kind in ["agent", "consent", "share"] {
        for (i, _) in personal.clone() {
            add(kind, Some(i as i32));
        }
    }
    if plan.workspace_id.is_some() {
        for (i, agent) in plan.agents.iter().enumerate() {
            if agent.kind == Kind::WorkspaceAgent {
                add("workspace_agent", Some(i as i32));
            } else if agent.department_id.is_some() {
                add("department_membership", Some(i as i32));
            }
        }
    }
    if plan
        .agents
        .iter()
        .any(|a| a.kind == Kind::Connected && !a.open)
    {
        add("runtime", None);
        add("connect_runtime", None);
        for (i, a) in plan.agents.iter().enumerate() {
            if a.kind == Kind::Connected && !a.open {
                add("register", Some(i as i32));
                if a.id.is_some() {
                    add("bind", Some(i as i32));
                }
            }
        }
    }
    for (i, a) in plan.agents.iter().enumerate() {
        if a.kind == Kind::Cma {
            add("cma_permission", Some(i as i32));
            add("cma_registration", Some(i as i32));
        }
    }
    for (i, department) in plan.departments.iter().enumerate() {
        if !plan.vacant(&department.lead) {
            add("department", Some(i as i32));
        }
    }
    if head.phase == cma::create::PHASE {
        add("cma_permission", Some(0));
        add("cma_registration", Some(0));
    } else if plan.workspace_id.is_some() {
        if plan.appoints() {
            add("coordinator", None);
        }
        add("hire_ready", None);
    } else {
        if !plan.vacant(&plan.coordinator) {
            add("coordinator", None);
        }
        add("limits", None);
        if start_goal {
            add("goal", None);
        }
    }
    Creation {
        nonce,
        session_id: person.sid.to_string(),
        start_goal,
        steps,
        epoch: 0,
        due_at: bson::DateTime::now(),
        paused: false,
        complete: false,
        stopped: false,
        notified: false,
    }
}

pub(in crate::services::assistant_workspaces) fn result<'a>(
    run: &'a Creation,
    kind: &str,
    index: Option<i32>,
) -> Option<&'a str> {
    run.steps
        .iter()
        .find(|s| s.kind == kind && s.index == index)?
        .result
        .as_deref()
}

pub(in crate::services::assistant_workspaces) fn remote(
    run: &Creation,
    index: usize,
) -> Option<&str> {
    let i = Some(index as i32);
    result(run, "share", i)
        .or_else(|| {
            // Never unblock assignments on a keyed registration until its
            // binding receipt has also been recorded.
            let keyed = run.steps.iter().any(|s| s.kind == "bind" && s.index == i);
            result(run, if keyed { "bind" } else { "register" }, i)
        })
        .or_else(|| result(run, "cma_registration", i))
        .or_else(|| result(run, "workspace_agent", i))
}

pub(in crate::services::assistant_workspaces) fn dependencies(plan: &Plan, s: &Step) -> Vec<usize> {
    let refs = match s.kind.as_str() {
        "department" => {
            let d = &plan.departments[s.index.unwrap() as usize];
            std::iter::once(&d.lead)
                .chain(&d.agents)
                .collect::<Vec<_>>()
        }
        "coordinator" => vec![&plan.coordinator],
        "goal" | "hire_ready" => {
            return (0..plan.agents.len())
                // A completed appointment needs only its live identity check.
                // Department hires still have to be available for assignment.
                .filter(|&i| {
                    !plan.agents[i].open
                        && (s.kind != "hire_ready" || plan.agents[i].reference != plan.coordinator)
                })
                .collect();
        }
        _ => return s.index.map(|i| i as usize).into_iter().collect(),
    };
    plan.agents
        .iter()
        .enumerate()
        .filter_map(|(i, a)| (!a.open && refs.contains(&&a.reference)).then_some(i))
        .collect()
}

fn runnable(plan: &Plan, run: &Creation, s: &Step) -> bool {
    if s.kind == "workspace" {
        return true;
    }
    if result(run, "workspace", None).is_none() {
        return false;
    }
    match s.kind.as_str() {
        // The background process never has permission to send a grant.
        "cma_permission" => false,
        "cma_registration" => result(run, "cma_permission", s.index).is_some(),
        "agent" => result(run, "connection", None).is_some(),
        "consent" => result(run, "agent", s.index).is_some(),
        "share" => result(run, "consent", s.index).is_some(),
        "connect_runtime" => result(run, "runtime", None).is_some(),
        "register" => result(run, "connect_runtime", None).is_some(),
        "bind" => result(run, "register", s.index).is_some(),
        "department_membership" => result(run, "share", s.index).is_some(),
        "department" | "coordinator" => dependencies(plan, s)
            .iter()
            .all(|i| remote(run, *i).is_some()),
        "goal" | "hire_ready" => run
            .steps
            .iter()
            .all(|other| other.kind == s.kind || other.result.is_some()),
        _ => true,
    }
}

pub(super) fn status(run: &Creation) -> &'static str {
    if run.stopped {
        "stopped"
    } else if run.complete {
        "complete"
    } else if run.paused {
        "paused"
    } else {
        "running"
    }
}

pub(super) fn progress(row: &Proposal) -> Value {
    let Some(run) = &row.creation else {
        return Value::Null;
    };
    let steps: Vec<_> = run
        .steps
        .iter()
        .map(|s| {
            let status = if s.result.is_some() {
                "done"
            } else if s.reason.as_deref() == Some(WAIT)
                || (s.retry.is_some() && !run.paused && !run.complete)
            {
                "running"
            } else if s.reason.is_some()
                || (s.kind == "cma_permission" && result(run, "workspace", None).is_some())
            {
                "blocked"
            } else {
                "pending"
            };
            json!({"kind":s.kind,"index":s.index,"status":status,"reason":s.reason})
        })
        .collect();
    json!({"start_goal":run.start_goal,"workspace_id":result(run,"workspace",None),
        "status":status(run),"steps":steps})
}

fn removable(plan: &Plan, run: &Creation, coordinator: Option<i32>) -> Vec<i32> {
    plan.agents
        .iter()
        .enumerate()
        .filter_map(|(i, a)| {
            let index = i as i32;
            (a.kind == Kind::NewSpecialist
                && coordinator != Some(index)
                && result(run, "agent", Some(index)).is_some())
            .then_some(index)
        })
        .collect()
}

fn removal_review(run: &Creation, created: &[i32]) -> String {
    canonical_digest(&json!([run.nonce, run.epoch, created]))
}

// Only the signed-in card gets current personal permissions. Completed
// publication steps are historical and can outlive their shares.
pub(super) async fn hire_progress(
    state: &AppState,
    person: Person,
    plan: &Plan,
    run: &Creation,
    progress: &mut Value,
) -> Result<()> {
    use crate::models::guild_share::{COLLECTION_NAME, Share, Status};
    let Some(ws) = plan.workspace_id.as_deref() else {
        return Ok(());
    };
    // The workspace may have appointed a removed specialist since the
    // pre-removal check. Its old registration can outlive local retirement.
    if run.stopped
        && run
            .steps
            .iter()
            .any(|s| s.kind == "agent" && s.reason.as_deref() == Some("removed"))
    {
        use provision::hire::LiveCoordinator;
        let missing = match provision::hire::live_coordinator(state, person, ws, run).await {
            Ok(LiveCoordinator::Vacant) => true,
            Ok(LiveCoordinator::Hire(index)) => run.steps.iter().any(|s| {
                s.kind == "agent"
                    && s.index == Some(index)
                    && s.reason.as_deref() == Some("removed")
            }),
            Ok(LiveCoordinator::Other) => false,
            Err(_) => {
                progress["coordinator_unavailable"] = json!(true);
                false
            }
        };
        if missing {
            progress["coordinator_missing"] = json!(true);
        }
    }
    let ids: Vec<_> = run
        .steps
        .iter()
        .filter(|s| s.kind == "agent" && s.reason.as_deref() != Some("removed"))
        .filter_map(|s| s.result.as_deref())
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let shares: Vec<Share> = state
        .db
        .collection::<Share>(COLLECTION_NAME)
        .find(
            doc! {"user_id":person.user.to_string(), "organization":null,
            "workspace_id":ws, "agent_id":{"$in":ids}, "desired":true},
        )
        .await?
        .try_collect()
        .await?;
    let coordinator = if run.paused && !removable(plan, run, None).is_empty() {
        match provision::hire::live_coordinator(state, person, ws, run).await {
            Ok(live) => {
                let current = live.hire_index();
                let created = removable(plan, run, current);
                if !created.is_empty() {
                    progress["removal_review"] = json!(removal_review(run, &created));
                }
                current
            }
            Err(_) => {
                progress["coordinator_unavailable"] = json!(true);
                None
            }
        }
    } else {
        None
    };
    for (slot, step) in run.steps.iter().enumerate() {
        if step.kind != "agent" || step.reason.as_deref() == Some("removed") {
            continue;
        }
        let Some(id) = &step.result else { continue };
        let row = &mut progress["steps"][slot];
        if coordinator.is_some() && step.index == coordinator {
            row["live_coordinator"] = json!(true);
        }
        if let Some(share) = shares
            .iter()
            .find(|s| s.agent_id == *id && s.ended_generation != Some(s.generation))
        {
            if share.status == Status::Active
                && share.remote_id.is_some()
                && share.observed_generation == Some(share.generation)
            {
                row["active_share"] = json!({"access":share.access, "tools":share.tools});
            } else if matches!(share.status, Status::Pending | Status::Retrying) {
                row["share_pending"] = json!(true);
            }
        }
    }
    Ok(())
}

pub(super) async fn pending(db: &Database, owner: &str) -> Result<Value> {
    let mut rows: Vec<_> = db
        .collection::<Proposal>(COLLECTION_NAME)
        .find(doc! {"user_id":owner,"phase":"head","creation.complete":false})
        .sort(doc! {"created_at":-1,"_id":-1})
        .limit(store::MAX_LIST)
        .await?
        .try_collect()
        .await?;
    store::filter_visible(db, owner, &mut rows).await;
    let proposals: Vec<_> = rows
        .iter()
        .map(|r| {
            let mut card = store::reference(r);
            card["progress"] = progress(r);
            card
        })
        .collect();
    Ok(json!({"proposals":proposals}))
}

pub(super) fn identity(head: &Proposal) -> Document {
    doc! {"_id":&head.id,"phase":&head.phase,"user_id":&head.user_id,"generation":head.generation,"digest":&head.digest,
    "approved_at":{"$type":"date"},"creation.complete":false}
}

async fn authorize(state: &AppState, person: Person) -> Result<()> {
    Actor::Human(person).check(state, true).await?;
    security_readiness_service::require_serving(&state.db, CREATE_READY).await?;
    Ok(())
}

async fn job(state: &AppState, person: Person, id: &str, request: &JobRequest) -> Result<Proposal> {
    authorize(state, person).await?;
    let head = store::current(&state.db, &person.user.to_string(), id).await?;
    if head.digest != request.digest || head.generation != request.version {
        return Err(Error::Changed);
    }
    Ok(head)
}

pub(super) async fn stop(
    state: &AppState,
    person: Person,
    id: &str,
    request: JobRequest,
    remove: bool,
) -> Result<()> {
    let reviewed = request.removal_review.is_some();
    if request.key_prefix.is_some() || (!remove && reviewed) {
        return Err(Error::Invalid);
    }
    let head = job(state, person, id, &request).await?;
    if request.draft_only && head.creation.is_some() {
        return Err(Error::Changed);
    }
    let mut created = Vec::new();
    if head.creation.is_none() || remove {
        let (_, payload) = store::open(state, &head, head.generation).await?;
        let mut plan: Plan =
            serde_json::from_value(payload["plan"].clone()).map_err(|_| Error::Changed)?;
        templates::restore(state, &mut plan, &payload, &head.user_id).await?;
        if json!(head.app_plan) != payload["receipt"] {
            return Err(Error::Conflict);
        }
        if plan.workspace_id.is_some() {
            plans::hire_ready(state, &head.user_id).await?;
        } else if !request.draft_only || head.app_plan.is_none() || remove {
            return Err(Error::Conflict);
        }
        plan.validate(true)?;
        if !remove {
            check_version(&head, request.version, &request.digest)?;
            let mut declined = prepare(&head, &plan, person, false);
            declined.session_id.clear();
            declined.steps.clear();
            declined.stopped = true;
            declined.complete = true;
            store::save(state, Actor::Human(person), &head, Write::Decline(declined)).await?;
            return Ok(());
        }
        let run = head.creation.as_ref().ok_or(Error::Conflict)?;
        if run.stopped || (reviewed && !run.paused) {
            return Ok(());
        }
        if !run.paused || run.complete || removable(&plan, run, None).is_empty() {
            return Err(Error::Conflict);
        }
        let ws = plan.workspace_id.as_deref().ok_or(Error::Conflict)?;
        let current = provision::hire::live_coordinator(state, person, ws, run)
            .await?
            .hire_index();
        created = removable(&plan, run, current);
        // Older pages omit the review for department hires. A mismatch
        // returns the current card for a new decision without removing anyone.
        let matches = match request.removal_review {
            Some(review) => review == removal_review(run, &created),
            None => !plan.appoints(),
        };
        if created.is_empty() || !matches {
            return Ok(());
        }
    }
    let run = head.creation.as_ref().ok_or(Error::Conflict)?;
    if run.stopped {
        return Ok(());
    }
    if run.complete {
        return Err(Error::Conflict);
    }
    let db = &state.db;
    // Read the latest receipts inside every transaction attempt. Stopping
    // races both a new claimant and the currently leased worker.
    let input = (db, &head, person, remove, &created);
    transaction_service::run_db_only(db, &input, |tx, &(db, head, person, remove, created)| {
        Box::pin(async move {
            let actor = Actor::Human(person);
            store::recheck(tx, db, &head.user_id, actor).await?;
            let rows = db.collection::<Proposal>(COLLECTION_NAME);
            let Some(current) = rows.find_one(identity(head)).session(&mut *tx).await? else {
                return if reviewed { Ok(()) } else { Err(invalid()) };
            };
            let mut run = current.creation.clone().ok_or_else(invalid)?;
            if remove {
                if !run.paused
                    || head
                        .creation
                        .as_ref()
                        .is_none_or(|prior| prior.epoch != run.epoch)
                {
                    // Resume can also win between the live read and this transaction.
                    return if reviewed { Ok(()) } else { Err(invalid()) };
                }
                Box::pin(remove_created(db, tx, &current, &mut run, created)).await?;
            }
            run.session_id.clear();
            run.stopped = true;
            run.complete = true;
            run.paused = false;
            for s in &mut run.steps {
                if s.result.is_some() {
                    continue;
                }
                if s.reason.as_deref() == Some(WAIT) {
                    s.reason = None;
                } else if unconfirmed_dispatch(s, run.epoch) {
                    // An already dispatched request may still reach the receiver.
                    s.reason = Some("unknown".into());
                }
            }
            run.epoch += 1;
            plans::finished(db, tx, &current, &run).await?;
            let expiry = expire_version(db, tx, &current).await?;
            if !run.notified {
                notify(db, tx, &current, &run, false, None).await?;
                run.notified = true;
            }
            let job = bson::to_bson(&run).map_err(|_| invalid())?;
            let change = doc! {"$set":{"creation":job,"expires_at":expiry}};
            if rows
                .update_one(identity(&current), change)
                .session(&mut *tx)
                .await?
                .matched_count
                != 1
            {
                return Err(invalid());
            }
            store::audit(
                tx,
                db,
                actor,
                &current,
                if remove {
                    "workspace_hires_removed"
                } else {
                    "workspace_creation_stopped"
                },
            )
            .await
        })
    })
    .await
    .map_err(|e| match e {
        AppError::Conflict(_) => Error::Conflict,
        other => other.into(),
    })?;
    Ok(())
}

// The caller supplies no agent IDs. The key used for a new specialist is
// derived from the sealed decision and this particular creation nonce.
async fn remove_created(
    db: &Database,
    tx: &mut ClientSession,
    head: &Proposal,
    run: &mut Creation,
    created: &[i32],
) -> AppResult<()> {
    use crate::models::assistant_agent;
    let mut removed = false;
    for step in run
        .steps
        .iter_mut()
        .filter(|s| s.kind == "agent" && s.index.is_some_and(|i| created.contains(&i)))
    {
        let Some(id) = step.result.as_deref() else {
            continue;
        };
        if id != step_key(head, &run.nonce, "agent", step.index) {
            return Err(invalid());
        }
        let agent = db
            .collection::<assistant_agent::AssistantAgent>(assistant_agent::COLLECTION_NAME)
            .find_one(doc! {"_id":id,"user_id":&head.user_id,"kind":"specialist"})
            .session(&mut *tx)
            .await?
            .ok_or_else(invalid)?;
        if agent.destroyed_at.is_none() {
            Box::pin(assistant_team_service::retire_specialist_in_session(
                db, tx, &agent,
            ))
            .await?;
        }
        step.reason = Some("removed".into());
        removed = true;
    }
    if !removed {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn wake(run: &mut Creation, person: Person) {
    run.paused = false;
    run.notified = false;
    run.session_id = person.sid.to_string();
    run.due_at = bson::DateTime::now();
    run.epoch += 1;
    for s in &mut run.steps {
        if let Some(retry) = &mut s.retry {
            // Resume opens a new window without shortening a server delay.
            retry.deadline = later(RETRY_WINDOW);
            retry.delay_seconds = 0;
            if retry.due_at > run.due_at {
                continue;
            }
            s.retry = None;
        }
        if !matches!(s.reason.as_deref(), Some("changed" | "unknown")) {
            s.reason = None;
        }
    }
}

fn prefix_taken(run: &Creation) -> bool {
    run.steps
        .first()
        .is_some_and(|s| s.kind == "workspace" && s.reason.as_deref() == Some("prefix_taken"))
        && run.steps.iter().all(|s| s.result.is_none())
}

pub(super) fn suggestion(head: &Proposal, run: &Creation, payload: &Value) -> Option<String> {
    if run.stopped || !prefix_taken(run) || head.generation >= store::MAX_VERSIONS {
        return None;
    }
    // Validated prefixes have at most ten ASCII characters and start with a letter.
    let prefix = payload["plan"]["key_prefix"].as_str()?;
    let stem = prefix.trim_end_matches(|c: char| c.is_ascii_digit());
    let n = prefix[stem.len()..].parse::<u32>().unwrap_or(1);
    let taken = payload["rejected_prefixes"].as_array();
    (1..=store::MAX_VERSIONS as u32)
        .map(|offset| {
            let suffix = ((n + offset) % 1_000_000_000).to_string();
            format!("{}{suffix}", &stem[..stem.len().min(10 - suffix.len())])
        })
        .find(|candidate| taken.is_none_or(|list| !list.iter().any(|v| v == candidate)))
}

// The owner can amend only the rejected prefix. No write has succeeded, so
// the replacement version can use ordinary creation even on an older replica.
async fn change_prefix(
    state: &AppState,
    person: Person,
    head: &Proposal,
    run: &Creation,
    mut payload: Value,
    prefix: String,
) -> Result<()> {
    if head.generation >= store::MAX_VERSIONS {
        return Err(schema::issue("version", "version_limit"));
    }
    if payload["plan"]["key_prefix"] == prefix {
        return Err(Error::Conflict);
    }
    let mut rejected = payload["rejected_prefixes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    rejected.push(payload["plan"]["key_prefix"].clone());
    payload["rejected_prefixes"] = Value::Array(rejected);
    payload["plan"]["key_prefix"] = json!(prefix);
    payload["changes"] = json!(["key_prefix"]);
    payload["revision_turn_id"] = Value::Null;
    let mut plan =
        serde_json::from_value::<Plan>(payload["plan"].clone()).map_err(|_| Error::Changed)?;
    templates::restore(state, &mut plan, &payload, &head.user_id).await?;
    plan.validate(true)?;
    let mut next = head.clone();
    next.generation += 1;
    next.digest = store::digest(&next, &payload);
    next.write_attempts.clear();
    next.approved_at = Some(bson::DateTime::now().to_chrono());
    next.creation = None;
    let mut version = next.clone();
    version.phase = "proposal".into();
    version.app_plan = None;
    version.id = Uuid::new_v4().to_string();
    version.created_at = bson::DateTime::now().to_chrono();
    store::seal(state, &mut version, &payload).await?;
    next.creation = Some(prepare(&next, &plan, person, run.start_goal));
    let db = &state.db;
    let mut filter = identity(head);
    filter.extend(doc! {"creation.paused":true,"creation.epoch":run.epoch,
    "creation.steps.0.reason":"prefix_taken","creation.steps.0.result":null});
    let actor = Actor::Human(person);
    let context = (db, actor, head, &next, &version, &filter);
    transaction_service::run_db_only(
        db,
        &context,
        |tx, &(db, actor, head, next, version, filter)| {
            Box::pin(async move {
                store::recheck(tx, db, &head.user_id, actor).await?;
                let rows = db.collection::<Proposal>(COLLECTION_NAME);
                if rows
                    .replace_one(filter.clone(), next)
                    .session(&mut *tx)
                    .await?
                    .matched_count
                    != 1
                {
                    return Err(invalid());
                }
                expire_version(db, tx, head).await?;
                rows.insert_one(version).session(&mut *tx).await?;
                store::audit(tx, db, actor, next, "workspace_creation_approved").await
            })
        },
    )
    .await
    .map_err(|e| match e {
        AppError::Conflict(_) => Error::Changed,
        other => other.into(),
    })
}

pub(super) async fn resume(
    state: &AppState,
    person: Person,
    id: &str,
    r: JobRequest,
) -> Result<()> {
    if r.draft_only {
        return Err(Error::Invalid);
    }
    let head = job(state, person, id, &r).await?;
    let mut run = head.creation.clone().ok_or(Error::Conflict)?;
    if !run.paused || run.complete || r.removal_review.is_some() {
        return Err(Error::Conflict);
    }
    let (_, payload) = store::open(state, &head, head.generation).await?;
    if prefix_taken(&run) {
        Box::pin(change_prefix(
            state,
            person,
            &head,
            &run,
            payload,
            r.key_prefix.ok_or(Error::Conflict)?,
        ))
        .await?;
        kick(state, id);
        return Ok(());
    }
    if r.key_prefix.is_some() {
        return Err(Error::Conflict);
    }
    let mut plan: Plan =
        serde_json::from_value(payload["plan"].clone()).map_err(|_| Error::Changed)?;
    templates::restore(state, &mut plan, &payload, &head.user_id).await?;
    plan.validate(true)?;
    if plan.workspace_id.is_some() {
        Box::pin(provision::hire::recheck(
            state,
            person,
            &plan,
            &payload["resolved"],
            &run,
        ))
        .await?;
    }
    if run.steps.iter().any(|s| s.result.is_none())
        && !run.steps.iter().any(|s| {
            s.result.is_none()
                && !matches!(s.reason.as_deref(), Some("changed" | "unknown"))
                && runnable(&plan, &run, s)
        })
    {
        return Err(Error::Conflict);
    }
    let mut filter = identity(&head);
    filter.extend(doc! {"creation.paused":true,"creation.epoch":run.epoch});
    wake(&mut run, person);
    let saved = state
        .db
        .collection::<Proposal>(COLLECTION_NAME)
        .update_one(filter, doc! {"$set":{"creation":encode(&run)?}})
        .await?;
    if saved.modified_count != 1 {
        return Err(Error::Conflict);
    }
    kick(state, id);
    Ok(())
}

fn encode(value: &impl serde::Serialize) -> Result<bson::Bson> {
    bson::to_bson(value).map_err(|_| Error::Unavailable)
}

pub(super) fn later(secs: i64) -> bson::DateTime {
    bson::DateTime::from_chrono(Utc::now() + chrono::Duration::seconds(secs))
}

fn due() -> Document {
    doc! {"phase":"head","approved_at":{"$type":"date"},"creation.complete":false,"creation.paused":false,
    "creation.due_at":{"$lte":bson::DateTime::now()}}
}

async fn candidates(db: &Database, phase: &str) -> Result<Vec<Document>> {
    let mut filter = due();
    filter.insert("phase", phase);
    Ok(db
        .collection::<Document>(COLLECTION_NAME)
        .find(filter)
        .sort(doc! {"creation.due_at":1,"_id":1})
        .projection(doc! {"_id":1})
        .limit(4)
        .await?
        .try_collect()
        .await?)
}

pub(super) async fn sweep(state: &AppState) -> Result<()> {
    let db = transaction_service::durable_database(&state.db);
    let mut result = Ok(());
    let mut checked = false;
    for phase in ["head", cma::create::PHASE] {
        let batch = match candidates(&db, phase).await {
            Ok(rows) if rows.is_empty() => continue,
            Ok(rows) => rows,
            Err(error) => {
                result = Err(error);
                continue;
            }
        };
        // Idle replicas never check readiness or claim. Dispatch retains
        // its own live checks. One bad row cannot starve the rest of a batch.
        if !checked {
            security_readiness_service::require_serving(&db, CREATE_READY).await?;
            checked = true;
        }
        if phase == cma::create::PHASE {
            security_readiness_service::require_serving(&db, cma::create::READY).await?;
        }
        for row in batch {
            if state.shutdown.is_draining() {
                return result;
            }
            let Ok(id) = row.get_str("_id") else {
                result = Err(Error::Changed);
                continue;
            };
            let mut filter = due();
            filter.extend(doc! {"phase":phase,"_id":id});
            match claim_due(&db, filter).await {
                Ok(Some(head)) => {
                    let worker = state.clone();
                    state
                        .shutdown
                        .spawn_recurring(DbJob::WorkspaceSetup, async move {
                            if let Some(_work) = worker.shutdown.background() {
                                let _ = Box::pin(process_claim(&worker, &head)).await;
                            }
                        });
                }
                Ok(None) => {}
                Err(error) => result = Err(error),
            }
        }
    }
    result
}

async fn claim(db: &Database, id: Option<&str>) -> Result<Option<Proposal>> {
    let mut filter = due();
    if let Some(id) = id {
        if security_readiness_service::require_serving(db, cma::create::READY)
            .await
            .is_ok()
        {
            filter.insert("phase", doc! {"$in":["head",cma::create::PHASE]});
        }
        filter.insert("_id", id);
    }
    claim_due(db, filter).await
}

async fn claim_due(db: &Database, filter: Document) -> Result<Option<Proposal>> {
    Ok(db
        .collection::<Proposal>(COLLECTION_NAME)
        .find_one_and_update(
            filter,
            doc! {"$inc":{"creation.epoch":1_i64},"$set":{"creation.due_at":later(LEASE)}},
        )
        .sort(doc! {"creation.due_at":1})
        .return_document(ReturnDocument::After)
        .await?)
}

#[derive(Clone)]
struct RoleConsent {
    revision: crate::models::workspace_template::Template,
    links: store::RoleLinks,
}

// Local writes and their receipts always commit together. A late worker
// cannot leave grants or consent behind after the next epoch takes over.
#[derive(Clone)]
pub(crate) struct Ticket {
    requirements: templates::PlanRequirements,
    role: Option<Box<RoleConsent>>,
    filter: Document,
    observed: Option<String>,
    attempted_at: Option<bson::DateTime>,
    pub(crate) earlier_creation_uncertain: bool,
    appointment_epoch: Option<i64>,
    slot: usize,
    person: Person,
}
impl Ticket {
    fn new(head: &Proposal, run: &Creation, slot: usize, person: Person, plan: &Plan) -> Self {
        let mut ticket = Self::lease(head, run, slot, person);
        ticket.requirements = templates::PlanRequirements::for_plan(plan);
        ticket
    }
    pub(super) fn lease(head: &Proposal, run: &Creation, slot: usize, person: Person) -> Self {
        let mut filter = identity(head);
        filter.extend(doc!{"creation.epoch":run.epoch,"creation.paused":false,"creation.session_id":&run.session_id,
            format!("creation.steps.{slot}.result"):null, format!("creation.steps.{slot}.key"):&run.steps[slot].key});
        if head.phase == cma::create::PHASE {
            filter.insert("creation.stopped", false);
        }
        Self {
            requirements: Default::default(),
            role: None,
            filter,
            observed: None,
            attempted_at: run.steps[slot].attempted_at,
            earlier_creation_uncertain: run.steps[slot].attempted_at.is_some()
                && !head.cma.as_ref().is_some_and(|c| c.credential_retry),
            appointment_epoch: (run.steps[slot].kind == "coordinator").then_some(run.epoch),
            slot,
            person,
        }
    }
    pub(super) fn live(&self) -> Document {
        let mut filter = self.filter.clone();
        filter.insert("creation.due_at", doc! {"$gt":bson::DateTime::now()});
        if filter.get_str("phase") == Ok(cma::create::PHASE) {
            filter.insert("created_at", doc! {"$gt":later(-86400)});
        }
        filter
    }
    // Final dispatch fence after receiver lookups and credential minting.
    // A stopped or superseded lease cannot start another receiver write.
    pub(in crate::services::assistant_workspaces) async fn check_dispatch(
        &self,
        state: &AppState,
    ) -> Result<()> {
        if self.filter.get_str("phase") == Ok(cma::create::PHASE) {
            cma::create::gate(state, self.person).await?;
        }
        self.requirements.check(state).await?;
        // Commit intent against the same document as Stop. An interrupted
        // read-only preflight must not start the seven-day replay window.
        let mut set = doc! {
            format!("creation.steps.{}.attempted_at",self.slot):
                self.attempted_at.unwrap_or_else(bson::DateTime::now)
        };
        // A retry within this claim also supersedes the previous refusal.
        if self.appointment_epoch.is_some() {
            set.insert(
                format!("creation.steps.{}.appointment_refused_epoch", self.slot),
                bson::Bson::Null,
            );
        }
        self.update(state, set).await
    }
    // Write the new generation against the same document as Stop. A snapshot
    // read alone would allow both transactions to commit. This is not a send.
    pub(crate) async fn reserve_creation(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        generation: i64,
    ) -> AppResult<()> {
        self.write_creation(db, tx, doc! {"cma.sandbox_generation":generation})
            .await
    }
    pub(crate) async fn mark_creation(
        &self,
        db: &Database,
        tx: &mut ClientSession,
    ) -> AppResult<()> {
        // A lost reply to this dispatch must follow normal outcome recovery.
        let set = doc! {format!("creation.steps.{}.attempted_at",self.slot):bson::DateTime::now(),
        "cma.credential_retry":false};
        self.write_creation(db, tx, set).await
    }
    async fn write_creation(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        set: Document,
    ) -> AppResult<()> {
        store::recheck(
            tx,
            db,
            &self.person.user.to_string(),
            Actor::Human(self.person),
        )
        .await?;
        let mut filter = self.live();
        filter.insert("cma.operation", bson::Bson::Null);
        if db
            .collection::<Proposal>(COLLECTION_NAME)
            .update_one(filter, doc! {"$set":set})
            .session(tx)
            .await?
            .matched_count
            != 1
        {
            return Err(invalid());
        }
        Ok(())
    }
    pub(crate) async fn commit(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        id: &str,
    ) -> AppResult<()> {
        store::recheck(
            tx,
            db,
            &self.person.user.to_string(),
            Actor::Human(self.person),
        )
        .await?;
        let update = doc! {"$set":{format!("creation.steps.{}.result",self.slot):id,
        format!("creation.steps.{}.reason",self.slot):null, format!("creation.steps.{}.retry",self.slot):null}};
        let write = db
            .collection::<Proposal>(COLLECTION_NAME)
            .update_one(self.live(), update)
            .session(&mut *tx)
            .await?;
        if write.matched_count != 1 {
            return Err(AppError::Conflict("Workspace creation changed".into()));
        }
        if let Some(RoleConsent { revision, links }) = self.role.as_deref() {
            use crate::models::workspace_template;
            if id != revision.generation.to_string() {
                return Err(invalid());
            }
            db.collection::<workspace_template::Template>(workspace_template::COLLECTION_NAME)
                .insert_one(revision)
                .session(&mut *tx)
                .await?;
            if let Some(history) = &links.history {
                db.collection::<Proposal>(COLLECTION_NAME)
                    .insert_one(history)
                    .session(&mut *tx)
                    .await?;
            }
            for (version, sealed) in &links.versions {
                let write = db
                    .collection::<Proposal>(COLLECTION_NAME)
                    .update_one(
                        doc! {"_id":version, "user_id":&revision.user_id, "phase":"proposal"},
                        doc! {"$set":{"sealed":sealed}},
                    )
                    .session(&mut *tx)
                    .await?;
                if write.matched_count != 1 {
                    return Err(invalid());
                }
            }
        }
        Ok(())
    }
}

pub(in crate::services::assistant_workspaces) struct Work<'a> {
    pub state: &'a AppState,
    pub person: Person,
    pub head: &'a Proposal,
    pub payload: &'a Value,
    pub plan: &'a Plan,
    pub run: &'a Creation,
}

fn invalid() -> AppError {
    AppError::Conflict("Workspace setup needs review".into())
}

impl Ticket {
    pub(crate) fn check_agent(
        &self,
        agent: &crate::models::assistant_agent::AssistantAgent,
    ) -> AppResult<()> {
        if self.observed.as_ref() != Some(&inventory::authority(agent)) {
            return Err(invalid());
        }
        Ok(())
    }

    pub(crate) async fn actor(
        &self,
        state: &AppState,
    ) -> AppResult<crate::services::audit_service::AuditActor> {
        self.person.check(state).await?;
        Ok(crate::services::audit_service::AuditActor {
            user_id: self.person.user.to_string(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        })
    }
    pub(in crate::services::assistant_workspaces) async fn revision(
        &self,
        state: &AppState,
        s: &Step,
        rev: i64,
    ) -> Result<()> {
        if s.revision.is_some_and(|r| r != rev) {
            return Err(Error::Changed);
        }
        self.update(
            state,
            doc! {format!("creation.steps.{}.revision",self.slot):rev},
        )
        .await
    }
    pub(in crate::services::assistant_workspaces) async fn refused(
        &self,
        state: &AppState,
        step: &Step,
        attempt: Option<i64>,
    ) -> Result<()> {
        let mut set = Document::new();
        if let Some(attempt) = attempt {
            set.insert(format!("write_attempts.{}", step.key), attempt + 1);
        }
        if let Some(epoch) = self.appointment_epoch {
            set.insert(
                format!("creation.steps.{}.appointment_refused_epoch", self.slot),
                epoch,
            );
        }
        self.update(state, set).await
    }

    async fn update(&self, state: &AppState, set: Document) -> Result<()> {
        let db = transaction_service::durable_database(&state.db);
        let saved = db
            .collection::<Proposal>(COLLECTION_NAME)
            .update_one(self.live(), doc! {"$set":set})
            .await?;
        if saved.matched_count != 1 {
            return Err(Error::Changed);
        }
        Ok(())
    }
}

fn local_step(s: &Step) -> bool {
    matches!(s.kind.as_str(), "agent" | "share" | "consent" | "limits")
}

fn unconfirmed_dispatch(s: &Step, epoch: i64) -> bool {
    if s.kind == "coordinator" {
        // All workers advance the epoch on claim, including older workers
        // that leave a prior refusal untouched on dispatch.
        return s.attempted_at.is_some() && s.appointment_refused_epoch != Some(epoch);
    }
    s.attempted_at.is_some()
        && !local_step(s)
        && matches!(s.reason.as_deref(), None | Some("unavailable"))
}

const RETRY_WINDOW: i64 = 300;

pub(super) fn backoff(
    previous: Option<&StepRetry>,
    error: &Error,
    now: bson::DateTime,
) -> Option<StepRetry> {
    let minimum = match error {
        Error::RetryAfter(_, _, delay) => *delay,
        Error::Unavailable | Error::Reason(_, "cma_waiting" | "idempotency_in_flight") => {
            Duration::ZERO
        }
        _ => return None,
    };
    let delay_seconds = previous.map_or(3, |r| r.delay_seconds.saturating_mul(2).clamp(3, 60));
    let after = |ms| bson::DateTime::from_millis(now.timestamp_millis().saturating_add(ms));
    let minimum_ms = i64::try_from(minimum.as_millis()).unwrap_or(i64::MAX);
    Some(StepRetry {
        deadline: previous.map_or_else(|| after(RETRY_WINDOW * 1000), |r| r.deadline),
        due_at: after(minimum_ms.max(delay_seconds * 1000)),
        delay_seconds,
    })
}

fn next_wait(run: &Creation, now: bson::DateTime) -> Option<Duration> {
    run.steps
        .iter()
        .filter(|s| s.result.is_none())
        .filter_map(|s| {
            if let Some(retry) = &s.retry {
                if retry.deadline <= now {
                    return None;
                }
                let next = retry.due_at.min(retry.deadline).timestamp_millis();
                return Some(Duration::from_millis(
                    next.saturating_sub(now.timestamp_millis()).max(0) as u64,
                ));
            }
            (s.reason.as_deref() == Some(WAIT)).then_some(Duration::from_secs(3))
        })
        .min()
}

async fn execute(w: &Work<'_>, slot: usize) -> Result<()> {
    let s = &w.run.steps[slot];
    let mut ticket = Ticket::new(w.head, w.run, slot, w.person, w.plan);
    let prefix = format!("creation.steps.{slot}");
    let attempt = async {
        Box::pin(authorize(w.state, w.person)).await?;
        // The worker can retain a lease across many steps and retries.
        // A new serving replica must gate the next write too.
        ticket.requirements.check(w.state).await?;
        let dependencies = dependencies(w.plan, s);
        if s.kind != "hire_ready" || !dependencies.is_empty() {
            ticket.observed = Box::pin(inventory::check_step(
                w.state,
                w.person,
                w.plan,
                &w.payload["resolved"],
                w.run,
                &dependencies,
            ))
            .await?;
        }
        let mut set = doc! {format!("{prefix}.reason"):null};
        if local_step(s) && s.attempted_at.is_none() {
            set.insert(format!("{prefix}.attempted_at"), bson::DateTime::now());
        }
        let mut step;
        let s = if matches!(s.kind.as_str(), "workspace" | "department")
            && s.attempted_at.is_none()
            && !s.send_external_id
            && crate::services::guild::registration::capability_ready(
                &w.state.db,
                super::SETUP_IDS_READY,
            )
            .await?
            && crate::services::assistant_workspaces::operations::contract::available(w.state).await
        {
            step = s.clone();
            step.send_external_id = true;
            set.insert(format!("{prefix}.send_external_id"), true);
            &step
        } else {
            s
        };
        ticket.update(w.state, set).await?;
        if matches!(s.kind.as_str(), "agent" | "consent" | "share") {
            provision::existing(w).await?;
            ticket.requirements.check(w.state).await?;
            Box::pin(local::execute(w, &mut ticket, s)).await
        } else {
            Box::pin(provision::execute(w, &ticket, s)).await.map(Some)
        }
    };
    let outcome = tokio::time::timeout(Duration::from_secs(80), Box::pin(attempt))
        .await
        .unwrap_or(Err(Error::Unavailable));
    let change = match outcome {
        // Retain the approved step, session and idempotency key. Recovery
        // checks the live session and workspace before doing any more work.
        Err(e @ Error::Reason(_, "workspace_stopped")) => return Err(e),
        Ok(None) => return Ok(()),
        Ok(Some(v)) => {
            // An appointment stands even when a later hire fails or the
            // person stops setup. Close its exact vacancy with this receipt.
            if s.kind == "coordinator"
                && w.plan.appoints()
                && let Some(change) =
                    templates::coordinator_vacancy(w.state, &w.head.user_id, w.plan).await?
            {
                let db = &w.state.db;
                let context = (db, &ticket, &v, &change, &w.head.user_id);
                transaction_service::run_db_only(
                    db,
                    &context,
                    |tx, &(db, ticket, id, change, owner)| {
                        Box::pin(async move {
                            ticket.commit(db, tx, id).await?;
                            change.persist(db, tx, owner).await
                        })
                    },
                )
                .await?;
                return Ok(());
            }
            doc! {format!("{prefix}.result"):v,format!("{prefix}.reason"):null,format!("{prefix}.retry"):null}
        }
        Err(e) => {
            let retry = backoff(s.retry.as_ref(), &e, bson::DateTime::now());
            let reason = match e {
                Error::Reason(_, "prefix_taken") => "prefix_taken",
                Error::Reason(_, "cma_waiting") => "cma_waiting",
                Error::Reason(_, "cma_paused") => "cma_paused",
                Error::Reason(_, "unknown") => "unknown",
                _ if !provision::within_window(s) && !local_step(s) => "unknown",
                Error::Reason(_, code) | Error::RetryAfter(_, code, _)
                    if crate::services::guild::refusals::message(code).is_some() =>
                {
                    code
                }
                Error::Reason(_, "limit_reached") => "limit",
                Error::Changed | Error::Plan { .. } | Error::Invalid => "changed",
                Error::Refused | Error::Missing => "access",
                Error::Busy
                    if s.kind == "share"
                        && s.attempted_at.is_none_or(|t| {
                            t.to_chrono() > Utc::now() - chrono::Duration::minutes(2)
                        }) =>
                {
                    WAIT
                }
                Error::Conflict
                | Error::Reason(_, "already_exists" | "invalid_state" | "idempotency_conflict") => {
                    "conflict"
                }
                Error::Reason(_, "agents_disabled" | "person_required") => "access",
                _ => "unavailable",
            };
            let retry = retry.filter(|_| reason != "unknown");
            doc! {format!("{prefix}.reason"):reason,format!("{prefix}.retry"):encode(&retry)?}
        }
    };
    ticket.update(w.state, change).await
}

fn held(row: &Proposal, run: &Creation) -> Document {
    let mut filter = identity(row);
    filter.extend(doc!{"creation.epoch":run.epoch,"creation.paused":false,"creation.due_at":{"$gt":bson::DateTime::now()}});
    filter
}

/// Queue one status event in the private originating conversation. A
/// deleted or repurposed thread is never replaced by another destination.
async fn notify(
    db: &Database,
    tx: &mut ClientSession,
    head: &Proposal,
    run: &Creation,
    complete: bool,
    suggestion: Option<(&str, &str)>,
) -> AppResult<()> {
    // An app-created chat has no model turn to continue. The card shows progress.
    if head.app_plan.is_some() {
        return Ok(());
    }
    let source = doc! {
        "_id":&head.conversation_id,"user_id":&head.user_id,"role":"orchestrator",
        "guest_turn":{"$ne":true},"shared_agent_thread":{"$ne":true},"group_id":null,
        "collaboration":null,"channel":null,"reply_channel":null,"platform_thread":null,
        "guild_run_id":null,"guild_continuation":null,"invocation_controlled":{"$ne":true},
        "agent_owner_id":{"$in":[null,&head.user_id]},"automation_thread":{"$ne":true},
        "deliver_also.0":{"$exists":false},"credential_invocation_id":null,"report_to":null,
        "voice_parent_conversation_id":null,"guest_model_setup":{"$ne":true},
    };
    let Some(thread) = db
        .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
        .find_one(source)
        .session(&mut *tx)
        .await?
    else {
        return Ok(());
    };
    let Some(id) = thread.agent_id.as_deref() else {
        return Ok(());
    };
    if db
        .collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .find_one(doc! {"_id":id,"user_id":&head.user_id,"kind":"nyxbot","destroyed_at":null})
        .projection(doc! {"_id":1})
        .session(&mut *tx)
        .await?
        .is_none()
    {
        return Ok(());
    }
    if thread.pending_events.len() >= assistant_nyxagent::MAX_PENDING_EVENTS {
        // A full chat queue must never prevent the owner from stopping.
        return if run.stopped { Ok(()) } else { Err(invalid()) };
    }
    let link = result(run, "workspace", None)
        .map(|ws| format!("/assistant/workspaces?workspace={ws}&map=team"));
    let blocked: Vec<_> = run
        .steps
        .iter()
        .filter(|s| s.result.is_none())
        .map(|s| json!({"step":s.kind,"index":s.index,"reason":s.reason}))
        .collect();
    let notice = json!({"proposal_id":head.id,"version":head.generation,"turn_id":head.turn_id,"complete":complete,"stopped":run.stopped,
        "workspace":link,"goal_requested":run.start_goal,"goal_started":result(run,"goal",None).is_some(),"unfinished":blocked});
    let guidance = if !run.stopped && prefix_taken(run) {
        match suggestion {
            Some((used,next)) => format!(
                "Name both prefixes in your reply. Say “{used} is used. Shall I take {next}?” Explain that only the prefix changes. Ask the owner to confirm it on the card."
            ),
            None => "The prefix is used. Ask the owner to stop setup and request a new proposal with a different prefix.".into(),
        }
    } else {
        String::new()
    };
    let mut event = assistant_team_service::event(
        "notice",
        format!(
            "Workspace setup result. Report this status to the owner. Do not perform setup actions. {guidance} {notice}"
        ),
        None,
    );
    // A pause can still be queued when this attempt finishes.
    event.id = format!(
        "workspace-setup-{}-{}-{}",
        head.id, head.generation, run.epoch
    );
    if !assistant_nyxagent::append_events_in_session(
        db,
        &head.user_id,
        &head.conversation_id,
        &[event],
        tx,
    )
    .await?
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) async fn expire_version(
    db: &Database,
    tx: &mut ClientSession,
    head: &Proposal,
) -> AppResult<bson::DateTime> {
    let expiry = later(7 * 86400);
    let version = doc! {"user_id":&head.user_id,"proposal_id":&head.id,"generation":head.generation,"phase":"proposal","digest":&head.digest};
    if db
        .collection::<Proposal>(COLLECTION_NAME)
        .update_one(version, doc! {"$set":{"expires_at":expiry}})
        .session(&mut *tx)
        .await?
        .matched_count
        != 1
    {
        return Err(invalid());
    }
    Ok(expiry)
}

async fn finish(
    db: &Database,
    head: &Proposal,
    run: &Creation,
    person: Person,
    payload: &Value,
    vacancies: Option<&templates::VacancyChange>,
) -> Result<()> {
    let proposed = suggestion(head, run, payload);
    let context = (
        db,
        head,
        run,
        person,
        vacancies,
        payload["plan"]["key_prefix"]
            .as_str()
            .zip(proposed.as_deref()),
    );
    transaction_service::run_db_only(
        db,
        &context,
        |tx, &(db, head, run, person, vacancies, proposed)| {
            Box::pin(finish_in_session(
                db, tx, head, run, person, vacancies, proposed,
            ))
        },
    )
    .await?;
    Ok(())
}

async fn finish_in_session(
    db: &Database,
    tx: &mut ClientSession,
    head: &Proposal,
    run: &Creation,
    person: Person,
    vacancies: Option<&templates::VacancyChange>,
    proposed: Option<(&str, &str)>,
) -> AppResult<()> {
    store::recheck(tx, db, &head.user_id, Actor::Human(person)).await?;
    let complete = run.steps.iter().all(|s| s.result.is_some());
    let rows = db.collection::<Proposal>(COLLECTION_NAME);
    let mut set = doc! {
        "creation.complete":complete,"creation.paused":!complete,"creation.session_id":"",
    };
    if !run.notified
        && (complete
            || result(run, "workspace", None).is_none()
            || !run
                .steps
                .iter()
                .any(|s| s.kind == "cma_permission" && s.result.is_none()))
    {
        notify(db, tx, head, run, complete, proposed).await?;
        set.insert("creation.notified", true);
    }
    if complete {
        if let Some(row) = vacancies {
            row.persist(db, tx, &head.user_id).await?;
        }
        plans::finished(db, tx, head, run).await?;
        set.insert("expires_at", expire_version(db, tx, head).await?);
    }
    if rows
        .update_one(held(head, run), doc! {"$set":set})
        .session(&mut *tx)
        .await?
        .matched_count
        != 1
    {
        return Err(invalid());
    }
    Ok(())
}

async fn drive(state: &AppState, head: &Proposal) -> Result<()> {
    let db = transaction_service::durable_database(&state.db);
    let mut run = head.creation.clone().ok_or(Error::Changed)?;
    let person = Person {
        user: head.user_id.parse().map_err(|_| Error::Changed)?,
        sid: run.session_id.parse().map_err(|_| Error::Changed)?,
    };
    authorize(state, person).await?;
    let (_, payload) = store::open(state, head, head.generation).await?;
    let mut plan: Plan =
        serde_json::from_value(payload["plan"].clone()).map_err(|_| Error::Changed)?;
    // An approved job checks plan support inside each step's retry window,
    // including when a new worker claims it. Template access still applies.
    templates::restore_template(state, &mut plan, &payload, &head.user_id).await?;
    templates::skills::restore(&mut plan, &payload["resolved"])?;
    plan.validate(true)?;
    if json!(head.app_plan) != payload["receipt"]
        || payload["create_ready"] != true
        || !complete(
            payload["resolved"]["agents"]
                .as_array()
                .ok_or(Error::Changed)?,
            &head.confirmed,
        )
    {
        return Err(Error::Changed);
    }
    if plan
        .agents
        .iter()
        .any(|a| a.kind == Kind::Connected && a.name.is_some())
        && !computers_enabled(state).await
    {
        return Err(Error::Unavailable);
    }
    let expected = steps_for(head, &plan, person, run.start_goal, run.nonce.clone());
    if expected.steps.len() != run.steps.len()
        || expected
            .steps
            .iter()
            .zip(&run.steps)
            .any(|(a, b)| a.key != b.key || a.index != b.index || a.kind != b.kind)
    {
        return Err(Error::Changed);
    }
    // On reclaim, repeat the final read if the previous worker lost its
    // lease after verification but before committing the app receipt.
    if let Some((slot, step)) = run
        .steps
        .iter_mut()
        .enumerate()
        .find(|(_, s)| s.kind == "hire_ready" && s.result.is_some())
    {
        step.result = None;
        if db
            .collection::<Proposal>(COLLECTION_NAME)
            .update_one(
                held(head, &run),
                doc! {"$set":{format!("creation.steps.{slot}.result"):null}},
            )
            .await?
            .matched_count
            != 1
        {
            return Err(Error::Changed);
        }
    }
    loop {
        for slot in 0..run.steps.len() {
            // Release a draining replica between steps. The sweep will claim
            // the next epoch without requiring another human decision.
            if state.shutdown.is_draining() {
                db.collection::<Proposal>(COLLECTION_NAME)
                    .update_one(
                        held(head, &run),
                        doc! {"$set":{"creation.due_at":bson::DateTime::now()}},
                    )
                    .await?;
                return Ok(());
            }
            let s = &run.steps[slot];
            let now = bson::DateTime::now();
            let blocked = match &s.retry {
                Some(retry) => now < retry.due_at || now >= retry.deadline,
                None => s.reason.as_deref().is_some_and(|r| r != WAIT),
            };
            if s.result.is_some() || blocked || !runnable(&plan, &run, s) {
                continue;
            }
            let w = Work {
                state,
                person,
                head,
                payload: &payload,
                plan: &plan,
                run: &run,
            };
            Box::pin(execute(&w, slot)).await?;
            let fresh = db
                .collection::<Proposal>(COLLECTION_NAME)
                .find_one_and_update(
                    held(head, &run),
                    doc! {"$set":{"creation.due_at":later(LEASE)}},
                )
                .return_document(ReturnDocument::After)
                .await?
                .ok_or(Error::Changed)?;
            run = fresh.creation.ok_or(Error::Changed)?;
        }
        let Some(wait) = next_wait(&run, bson::DateTime::now()) else {
            break;
        };
        // Recheck the epoch and renew after each bounded sleep. A long
        // Retry-After spans several leases and never advances a dispatch.
        let interval = wait.min(Duration::from_secs(30));
        tokio::select! {
            () = state.shutdown.intake_stopped() => continue,
            () = tokio::time::sleep(interval) => {},
        }
        if db
            .collection::<Proposal>(COLLECTION_NAME)
            .update_one(
                held(head, &run),
                doc! {"$set":{"creation.due_at":later(LEASE)}},
            )
            .await?
            .matched_count
            != 1
        {
            return Err(Error::Changed);
        }
    }
    let vacancies = templates::snapshot(state, &head.user_id, &plan, &run, &payload).await?;
    Box::pin(finish(
        &db,
        head,
        &run,
        person,
        &payload,
        vacancies.as_ref(),
    ))
    .await
}

async fn process(state: &AppState, id: Option<&str>) -> Result<()> {
    let db = transaction_service::durable_database(&state.db);
    let Some(head) = claim(&db, id).await? else {
        return Ok(());
    };
    process_claim(state, &head).await
}

async fn process_claim(state: &AppState, head: &Proposal) -> Result<()> {
    let db = transaction_service::durable_database(&state.db);
    if head.phase == cma::create::PHASE {
        return Box::pin(cma::create::drive(state, head)).await;
    }
    if let Err(error) = Box::pin(drive(state, head)).await {
        if matches!(error, Error::Reason(_, "workspace_stopped")) {
            return Ok(());
        }
        if state.shutdown.is_draining() {
            return Err(error);
        }
        if let Some(run) = &head.creation {
            db.collection::<Proposal>(COLLECTION_NAME)
                .update_one(
                    held(head, run),
                    doc! {"$set":{"creation.paused":true,"creation.session_id":""}},
                )
                .await?;
        }
        return Err(error);
    }
    Ok(())
}

pub(super) fn kick(state: &AppState, id: &str) {
    let state = state.clone();
    let id = id.to_owned();
    let shutdown = state.shutdown.clone();
    shutdown.spawn_recurring(DbJob::WorkspaceSetup, async move {
        if let Some(_work) = state.shutdown.background() {
            let _ = Box::pin(process(&state, Some(&id))).await;
        }
    });
}

pub(crate) fn spawn(state: AppState, driver: impl reconnect::Driver + 'static) {
    let requests_state = state.clone();
    state
        .shutdown
        .spawn_recurring(DbJob::WorkspaceSetup, async move {
            let mut timer = tokio::time::interval(Duration::from_secs(15));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            while let Some(_work) = requests_state.shutdown.tick(&mut timer).await {
                let _ = Box::pin(requests::sweep(&requests_state)).await;
            }
        });
    if state.workspaces.is_none() {
        return;
    }
    let shutdown = state.shutdown.clone();
    shutdown.spawn_recurring(DbJob::WorkspaceSetup, async move {
        let mut timer = tokio::time::interval(Duration::from_secs(15));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        while let Some(_work) = state.shutdown.tick(&mut timer).await {
            let _ = Box::pin(sweep(&state)).await;
            let _ = Box::pin(reconnect::sweep(&state, &driver)).await;
        }
    });
}

#[cfg(test)]
mod tests;
