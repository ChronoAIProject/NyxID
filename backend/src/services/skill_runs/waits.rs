//! Server-observed waits (#2331 Part 3): an action card, proxy approval or
//! connect link raised by the run's bound turn holds the step "waiting for
//! you". What the server sees wins: these hooks run at the trusted gates and
//! decisions, gated by markers already loaded (`ChatAuthority.skill_runs`,
//! the card's `skill_run_id`), so other paths issue no read. A decision never
//! starts a turn; denial and expiry fail the step with distinct codes.

use chrono::{DateTime, Utc};
use mongodb::{
    ClientSession, Database,
    bson::{Document, doc},
};

use super::steps::{self, code};
use crate::{
    errors::{AppError, AppResult},
    models::{
        approval_request::COLLECTION_NAME as APPROVALS,
        assistant_acknowledgement::{AssistantAcknowledgement, COLLECTION_NAME as ACKS},
        assistant_skill_run::{
            AssistantSkillRun, COLLECTION_NAME as RUNS, StepState, StepWait, WaitKind,
        },
        connect_link::COLLECTION_NAME as CONNECT_LINKS,
    },
    services::assistant_acknowledgement_service::ChatAuthority,
};

/// What NyxID currently sees for one wait.
enum Seen {
    Hold {
        expires_at: DateTime<Utc>,
        turn_bound: bool,
    },
    Allowed,
    Declined,
    Expired(Option<String>),
}

async fn find(
    db: &Database,
    session: Option<&mut ClientSession>,
    collection: &str,
    filter: Document,
) -> AppResult<Option<Document>> {
    let rows = db.collection::<Document>(collection);
    let query = rows.find_one(filter).projection(
        doc! {"status": 1, "expires_at": 1, "expiry_reason": 1, "last_error": 1,
        "execution_proposal.version": 1, "execution_proposal.v2.background_allowed": 1,
        "execution_proposal.v1.failure_code": 1, "execution_proposal.v2.failure_code": 1,
        "execution_proposal.v3.failure_code": 1, "execution_proposal.v4.failure_code": 1},
    );
    Ok(match session {
        Some(session) => query.session(session).await?,
        None => query.await?,
    })
}

fn expiry(row: &Document) -> Option<DateTime<Utc>> {
    row.get_datetime("expires_at").ok().map(|at| at.to_chrono())
}

/// Read the decision row a wait points at.
async fn seen(
    db: &Database,
    session: Option<&mut ClientSession>,
    owner: &str,
    kind: WaitKind,
    id: &str,
    now: DateTime<Utc>,
) -> AppResult<Seen> {
    let (collection, filter) = match kind {
        WaitKind::Acknowledgement => (ACKS, doc! {"_id": id, "user_id": owner}),
        // Every approval that can hold a step is an execution proposal whose
        // `user_id` (the person who must approve) is the chat's acting person,
        // the thread owner.
        WaitKind::Approval => (APPROVALS, doc! {"_id": id, "user_id": owner}),
        WaitKind::ConnectLink => (CONNECT_LINKS, doc! {"_id": id, "user_id": owner}),
        WaitKind::Question => {
            return Ok(Seen::Hold {
                expires_at: now,
                turn_bound: false,
            });
        }
    };
    let Some(row) = find(db, session, collection, filter).await? else {
        return Ok(Seen::Expired(None));
    };
    let proposal = row.get_document("execution_proposal").ok();
    let version = proposal.and_then(|p| {
        p.get_i64("version")
            .ok()
            .or_else(|| p.get_i32("version").ok().map(i64::from))
    });
    let turn_bound = kind == WaitKind::Approval
        && (proposal.is_none()
            || (version == Some(2)
                && !proposal
                    .and_then(|p| p.get_document("v2").ok())
                    .is_some_and(|p| p.get_bool("background_allowed").unwrap_or(false))));
    let reason = || {
        row.get_str("expiry_reason")
            .or_else(|_| row.get_str("last_error"))
            .ok()
            .or_else(|| {
                proposal
                    .and_then(|p| p.get_document(format!("v{}", version?)).ok())
                    .and_then(|p| p.get_str("failure_code").ok())
            })
            .map(str::to_owned)
    };
    Ok(match (kind, row.get_str("status").unwrap_or_default()) {
        (_, "pending") => match expiry(&row) {
            Some(at) if at > now => Seen::Hold {
                expires_at: at,
                turn_bound,
            },
            _ => Seen::Expired(reason()),
        },
        (WaitKind::Acknowledgement, "allowed" | "used")
        | (WaitKind::Approval, "approved")
        | (WaitKind::ConnectLink, "completed") => Seen::Allowed,
        (WaitKind::Acknowledgement, "denied")
        | (WaitKind::Approval, "rejected")
        | (WaitKind::ConnectLink, "cancelled") => Seen::Declined,
        _ => Seen::Expired(reason()),
    })
}

fn fail(
    step: &mut crate::models::assistant_skill_run::RunStep,
    code: &str,
    reason: Option<&str>,
    now: DateTime<Utc>,
) {
    step.state = StepState::Failed;
    step.outcome = steps::outcome(code, reason);
    step.ended_at = Some(now);
}

fn question_pending(step: &crate::models::assistant_skill_run::RunStep) -> bool {
    step.waits
        .iter()
        .any(|wait| wait.kind == WaitKind::Question && wait.pending())
}

/// Where a reconciliation runs.
#[derive(Clone, Copy)]
pub enum Mode<'a> {
    /// An eligible turn is being admitted and bound to the run. A connect link
    /// completed meanwhile, or the continuation of the exact allowed card,
    /// continues its step now.
    Admission {
        acknowledgement: Option<&'a str>,
        approvals: &'a [String],
    },
    /// The bound turn is ending: a proxy approval still pending cannot outlive
    /// it (`approval_wait_timed_out`).
    TurnEnd,
    /// The sweep: expiries only, nothing starts.
    Background,
}

/// Apply what the server sees to every wait still holding a step of `run`.
/// Reads one row per pending wait; no reads without one. Returns whether the
/// run changed.
pub async fn reconcile(
    db: &Database,
    mut session: Option<&mut ClientSession>,
    run: &mut AssistantSkillRun,
    now: DateTime<Utc>,
    mode: Mode<'_>,
) -> AppResult<bool> {
    let mut changed = false;
    let owner = run.user_id.clone();
    for step in run.steps.iter_mut() {
        if !matches!(
            step.state,
            StepState::Running | StepState::Waiting | StepState::Paused
        ) {
            continue;
        }
        for index in 0..step.waits.len() {
            let wait = step.waits[index].clone();
            if !wait.server() || !wait.pending() {
                continue;
            }
            let Some(id) = wait.id.as_deref() else {
                continue;
            };
            match seen(db, session.as_deref_mut(), &owner, wait.kind, id, now).await? {
                Seen::Hold {
                    turn_bound: true, ..
                } if matches!(mode, Mode::TurnEnd) => {
                    fail(
                        step,
                        code::EXPIRED,
                        Some(code::APPROVAL_WAIT_TIMED_OUT),
                        now,
                    );
                }
                Seen::Hold { .. } => continue,
                Seen::Allowed => step.waits[index].allowed = true,
                Seen::Declined => fail(step, code::DECLINED, None, now),
                Seen::Expired(reason) => fail(step, code::EXPIRED, reason.as_deref(), now),
            }
            changed = true;
            if step.state == StepState::Failed {
                break;
            }
        }
        if step.state == StepState::Failed {
            continue;
        }
        let holding = step.server_wait_pending() || question_pending(step);
        if holding || step.state == StepState::Running {
            continue;
        }
        let continues = match mode {
            Mode::Admission {
                acknowledgement,
                approvals,
            } => step.waits.iter().any(|wait| {
                wait.allowed
                    && (wait.kind == WaitKind::ConnectLink
                        || (wait.kind == WaitKind::Acknowledgement
                            && acknowledgement.is_some_and(|ack| wait.id.as_deref() == Some(ack)))
                        || (wait.kind == WaitKind::Approval
                            && approvals.iter().any(|id| wait.id.as_ref() == Some(id))))
            }),
            _ => false,
        };
        if continues {
            step.state = StepState::Running;
            step.running_since = Some(now);
            step.waits.retain(StepWait::pending);
            changed = true;
        } else if step.state == StepState::Waiting {
            step.state = StepState::Paused;
            changed = true;
        }
    }
    Ok(changed)
}

/// The step a new server wait belongs to: the running step, else the step
/// already waiting, else the first unfinished one.
fn current_step(run: &AssistantSkillRun) -> Option<usize> {
    run.steps
        .iter()
        .position(|s| s.state == StepState::Running)
        .or_else(|| run.steps.iter().position(|s| s.state == StepState::Waiting))
        .or_else(|| steps::first_unfinished(run))
}

fn gate(chat: &ChatAuthority) -> Option<(&str, &str)> {
    let run = chat.skill_runs.open_run_id.as_deref()?;
    let turn = chat.turn_id.as_deref()?;
    super::chat_eligible(chat).then_some((run, turn))
}

async fn bound_run(
    db: &Database,
    session: Option<&mut ClientSession>,
    chat: &ChatAuthority,
    run: &str,
    turn: &str,
) -> AppResult<Option<AssistantSkillRun>> {
    let runs = db.collection::<AssistantSkillRun>(RUNS);
    let query = runs.find_one(
        doc! {"_id": run, "user_id": &chat.user_id, "conversation_id": &chat.conversation_id,
        "agent_id": &chat.agent_id, "turn_id": turn, "open": true},
    );
    Ok(match session {
        Some(session) => query.session(session).await?,
        None => query.await?,
    })
}

/// Record a new server wait on the bound run's current step.
async fn hold(
    db: &Database,
    session: Option<&mut ClientSession>,
    chat: &ChatAuthority,
    kind: WaitKind,
    id: &str,
    expires_at: DateTime<Utc>,
) -> AppResult<()> {
    if gate(chat).is_none() {
        return Ok(());
    }
    match session {
        Some(session) => hold_in_session(db, session, chat, kind, id, expires_at).await,
        None => {
            let context = (db.clone(), chat.clone(), kind, id.to_owned(), expires_at);
            crate::services::transaction_service::run_db_only(
                db,
                &context,
                |session, (db, chat, kind, id, expires_at)| {
                    Box::pin(hold_in_session(db, session, chat, *kind, id, *expires_at))
                },
            )
            .await
        }
    }
}

async fn hold_in_session(
    db: &Database,
    session: &mut ClientSession,
    chat: &ChatAuthority,
    kind: WaitKind,
    id: &str,
    expires_at: DateTime<Utc>,
) -> AppResult<()> {
    let (run_id, turn) = gate(chat).expect("wait gate checked before transaction");
    let Some(run) = bound_run(db, Some(&mut *session), chat, run_id, turn).await? else {
        return Ok(());
    };
    let Some(index) = current_step(&run) else {
        return Ok(());
    };
    let now = Utc::now();
    let mut next = run.clone();
    let step = &mut next.steps[index];
    if step.state == StepState::Waiting
        && step
            .waits
            .iter()
            .any(|w| w.kind == kind && w.id.as_deref() == Some(id))
    {
        return own_wait_in_session(db, session, chat, kind, id, run_id).await;
    }
    steps::push_wait(
        &mut step.waits,
        StepWait {
            kind,
            id: Some(id.to_owned()),
            expires_at: Some(expires_at),
            allowed: false,
        },
    );
    step.state = StepState::Waiting;
    step.started_at = Some(step.started_at.unwrap_or(now));
    steps::bump(&mut next, now);
    #[cfg(test)]
    crate::services::durable_wake_tests::after("skill_run_hold_read").await;
    if !steps::store(
        db,
        Some(&mut *session),
        &run,
        &mut next,
        doc! {"turn_id": turn, "open": true},
    )
    .await?
    {
        return Err(AppError::Conflict("Skill run wait was not recorded".into()));
    }
    own_wait_in_session(db, session, chat, kind, id, run_id).await
}

async fn own_wait_in_session(
    db: &Database,
    session: &mut ClientSession,
    chat: &ChatAuthority,
    kind: WaitKind,
    id: &str,
    run_id: &str,
) -> AppResult<()> {
    let collection = match kind {
        WaitKind::Acknowledgement => Some(ACKS),
        WaitKind::Approval => Some(APPROVALS),
        _ => None,
    };
    if let Some(collection) = collection
        && db
            .collection::<Document>(collection)
            .update_one(
                doc! {"_id": id, "user_id": &chat.user_id, "$or": [
                {"skill_run_id": mongodb::bson::Bson::Null}, {"skill_run_id": run_id}]},
                doc! {"$set": {"skill_run_id": run_id}},
            )
            .session(session)
            .await?
            .matched_count
            != 1
    {
        return Err(AppError::Conflict(
            "Skill run wait ownership changed".into(),
        ));
    }
    Ok(())
}

/// `assistant_activity_decision::bind`, at every trusted gate: a card or
/// approval the bound turn raised holds the step (`executing=false`, only
/// while it is pending); using the owner's decision continues it
/// (`executing=true`). Joins the gate's transaction when it has one.
pub async fn bound(
    db: &Database,
    chat: &ChatAuthority,
    kind: &str,
    id: &str,
    executing: bool,
    mut session: Option<&mut ClientSession>,
) -> AppResult<()> {
    let wait_kind = match kind {
        "acknowledgement" => WaitKind::Acknowledgement,
        "approval" => WaitKind::Approval,
        _ => return Ok(()),
    };
    if gate(chat).is_none() {
        return Ok(());
    }
    let now = Utc::now();
    if !executing {
        if let Seen::Hold { expires_at, .. } = seen(
            db,
            session.as_deref_mut(),
            &chat.user_id,
            wait_kind,
            id,
            now,
        )
        .await?
        {
            hold(db, session, chat, wait_kind, id, expires_at).await?;
        }
        return Ok(());
    }
    match session {
        Some(session) => executing_in_session(db, session, chat, wait_kind, id).await,
        None => {
            let context = (db.clone(), chat.clone(), wait_kind, id.to_owned());
            crate::services::transaction_service::run_db_only(
                db,
                &context,
                |session, (db, chat, kind, id)| {
                    Box::pin(executing_in_session(db, session, chat, *kind, id))
                },
            )
            .await
        }
    }
}

async fn executing_in_session(
    db: &Database,
    session: &mut ClientSession,
    chat: &ChatAuthority,
    wait_kind: WaitKind,
    id: &str,
) -> AppResult<()> {
    let (run_id, turn) = gate(chat).expect("wait gate checked before transaction");
    let Some(run) = bound_run(db, Some(&mut *session), chat, run_id, turn).await? else {
        return Ok(());
    };
    let now = Utc::now();
    let mut next = run.clone();
    let mut found = false;
    for step in next.steps.iter_mut() {
        let before = step.waits.len();
        step.waits
            .retain(|w| !(w.kind == wait_kind && w.id.as_deref() == Some(id)));
        if step.waits.len() != before {
            found = true;
            if matches!(step.state, StepState::Waiting | StepState::Paused)
                && !step.server_wait_pending()
                && !question_pending(step)
            {
                step.state = StepState::Running;
                step.running_since = Some(now);
            }
        }
    }
    if found {
        steps::bump(&mut next, now);
        #[cfg(test)]
        crate::services::durable_wake_tests::after("skill_run_execution_wait_read").await;
        if !steps::store(
            db,
            Some(session),
            &run,
            &mut next,
            doc! {"turn_id": turn, "open": true},
        )
        .await?
        {
            return Err(AppError::Conflict("Skill run wait was not removed".into()));
        }
    }
    Ok(())
}

/// The run ID a connect-link watch `chat` creates owns from insertion
/// (`skill_run_id`): its turn is bound to an open run, so the run's step
/// may wait on the link and a Stop may retire its continuation. Decided from
/// the markers already in memory (no read), by the same gate [`connect_link`]
/// requires before it records a wait, so every watch a wait can name is
/// marked in its own insert.
pub fn marks_link_watch(chat: &ChatAuthority) -> Option<String> {
    gate(chat).map(|(run, _)| run.to_owned())
}

/// After `nyx__connect_service` hands out a hosted link (and its watch is
/// recorded, marked by [`marks_link_watch`]): the link holds the bound run's
/// current step.
pub async fn connect_link(db: &Database, chat: &ChatAuthority, link_id: &str) -> AppResult<()> {
    if gate(chat).is_none() {
        return Ok(());
    }
    if let Seen::Hold { expires_at, .. } = seen(
        db,
        None,
        &chat.user_id,
        WaitKind::ConnectLink,
        link_id,
        Utc::now(),
    )
    .await?
    {
        hold(db, None, chat, WaitKind::ConnectLink, link_id, expires_at).await?;
    }
    Ok(())
}

/// The owner decided an action card that holds a run step (decision
/// transaction). Allow pauses the step until the card's continuation uses it;
/// deny fails it (`declined`) and the run with it. Nothing starts a turn.
pub async fn decided_in_session(
    db: &Database,
    session: &mut ClientSession,
    ack: &AssistantAcknowledgement,
    allow: bool,
) -> AppResult<()> {
    let Some(run_id) = ack.skill_run_id.as_deref() else {
        return Ok(());
    };
    let Some(records) = decide_wait_in_session(
        db,
        session,
        &ack.user_id,
        &ack.conversation_id,
        run_id,
        WaitKind::Acknowledgement,
        &ack.id,
        WaitDecision::from(allow),
    )
    .await?
    else {
        return Ok(());
    };
    if !records.is_empty() {
        let records = mongodb::bson::to_bson(&records)
            .map_err(|error| AppError::Internal(error.to_string()))?;
        db.collection::<Document>(ACKS)
            .update_one(
                doc! {"_id": &ack.id, "user_id": &ack.user_id},
                doc! {"$set": {"skill_run_decision_audits": records}},
            )
            .session(session)
            .await?;
    }
    Ok(())
}

/// Metadata describing only the transitions committed by a decision.
pub type DecisionAudits = Vec<(&'static str, serde_json::Value)>;

/// An execution proposal decision joins its own authority/intent transaction.
/// Loaded thread markers gate all reads, including when the rollout flag is off.
pub async fn approval_decided_in_session(
    db: &Database,
    session: &mut ClientSession,
    source: &crate::models::assistant_conversation::AssistantConversation,
    approval: &crate::models::approval_request::ApprovalRequest,
    allow: bool,
) -> AppResult<DecisionAudits> {
    let Some(run_id) = approval
        .skill_run_id
        .as_deref()
        .filter(|run_id| source.open_skill_run_id.as_deref() == Some(*run_id))
    else {
        return Ok(vec![]);
    };
    Ok(decide_wait_in_session(
        db,
        session,
        &source.user_id,
        &source.id,
        run_id,
        WaitKind::Approval,
        &approval.id,
        WaitDecision::from(allow),
    )
    .await?
    .unwrap_or_default())
}

#[derive(Clone, Copy)]
enum WaitDecision<'a> {
    Allow,
    Deny,
    Expire(Option<&'a str>),
}
impl From<bool> for WaitDecision<'_> {
    fn from(allow: bool) -> Self {
        if allow { Self::Allow } else { Self::Deny }
    }
}

/// Settle a still-open originating wait. Durable approval ownership lets the
/// caller retire explanatory delivery even after Stop or wait-list replacement.
pub async fn approval_ended_in_session(
    db: &Database,
    session: &mut ClientSession,
    source: &crate::models::assistant_conversation::AssistantConversation,
    approval: &crate::models::approval_request::ApprovalRequest,
    reason: Option<&str>,
) -> AppResult<DecisionAudits> {
    let Some(run_id) = approval
        .skill_run_id
        .as_deref()
        .filter(|run_id| source.open_skill_run_id.as_deref() == Some(*run_id))
    else {
        return Ok(vec![]);
    };
    Ok(decide_wait_in_session(
        db,
        session,
        &source.user_id,
        &source.id,
        run_id,
        WaitKind::Approval,
        &approval.id,
        if approval.status == "rejected" {
            WaitDecision::Deny
        } else {
            WaitDecision::Expire(reason)
        },
    )
    .await?
    .unwrap_or_default())
}

#[allow(clippy::too_many_arguments)]
async fn decide_wait_in_session(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
    conversation: &str,
    run_id: &str,
    kind: WaitKind,
    id: &str,
    decision: WaitDecision<'_>,
) -> AppResult<Option<DecisionAudits>> {
    let Some(run) = db
        .collection::<AssistantSkillRun>(RUNS)
        .find_one(
            doc! {"_id": run_id, "user_id": owner, "conversation_id": conversation, "open": true},
        )
        .session(&mut *session)
        .await?
    else {
        return Ok(None);
    };
    store_wait_decision(db, session, run, kind, id, decision).await
}

async fn store_wait_decision(
    db: &Database,
    session: &mut ClientSession,
    run: AssistantSkillRun,
    kind: WaitKind,
    id: &str,
    decision: WaitDecision<'_>,
) -> AppResult<Option<DecisionAudits>> {
    let now = Utc::now();
    let mut next = run.clone();
    let mut changed = false;
    for step in next.steps.iter_mut() {
        let Some(index) = step
            .waits
            .iter()
            .position(|w| w.kind == kind && w.id.as_deref() == Some(id))
        else {
            continue;
        };
        if !matches!(step.state, StepState::Waiting | StepState::Paused) {
            continue;
        }
        changed = true;
        if matches!(decision, WaitDecision::Allow) {
            step.waits[index].allowed = true;
            if step.state == StepState::Waiting
                && !step.server_wait_pending()
                && !question_pending(step)
            {
                step.state = StepState::Paused;
            }
        } else {
            let (code, reason) = match decision {
                WaitDecision::Expire(reason) => (code::EXPIRED, reason),
                _ => (code::DECLINED, None),
            };
            fail(step, code, reason, now);
        }
    }
    if !changed {
        return Ok(None);
    }
    steps::fold_pending(&mut next);
    steps::bump(&mut next, now);
    if !steps::store(
        db,
        Some(&mut *session),
        &run,
        &mut next,
        doc! {"open": true},
    )
    .await?
    {
        return Ok(None);
    }
    steps::clear_marker(db, Some(session), &next).await?;
    Ok(Some(steps::audits(&run, &next)))
}

/// After a decision commits: emit only its committed transition metadata,
/// once. A decision on a retained card after the run ended has no records.
/// This follows the existing best-effort audit delivery contract.
pub async fn audit_decision(db: &Database, ack: &AssistantAcknowledgement) {
    if ack.skill_run_id.is_none() {
        return;
    }
    let Ok(Some(row)) = db
        .collection::<Document>(ACKS)
        .find_one_and_update(
            doc! {"_id": &ack.id, "user_id": &ack.user_id,
            "skill_run_decision_audits": {"$exists": true}},
            doc! {"$unset": {"skill_run_decision_audits": ""}},
        )
        .await
    else {
        return;
    };
    let Some(records) = row.get("skill_run_decision_audits") else {
        return;
    };
    let Ok(records) = mongodb::bson::from_bson::<Vec<(String, serde_json::Value)>>(records.clone())
    else {
        return;
    };
    for (event, data) in records {
        super::audit(db, &ack.user_id, None, &event, data).await;
    }
}
