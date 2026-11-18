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
use serde_json::json;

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
    Hold { expires_at: DateTime<Utc> },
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
    let query = rows
        .find_one(filter)
        .projection(doc! {"status": 1, "expires_at": 1, "expiry_reason": 1, "last_error": 1});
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
        WaitKind::Question => return Ok(Seen::Hold { expires_at: now }),
    };
    let Some(row) = find(db, session, collection, filter).await? else {
        return Ok(Seen::Expired(None));
    };
    let reason = |field: &str| row.get_str(field).ok().map(str::to_owned);
    Ok(match (kind, row.get_str("status").unwrap_or_default()) {
        (_, "pending") => match expiry(&row) {
            Some(at) if at > now => Seen::Hold { expires_at: at },
            _ => Seen::Expired(reason("expiry_reason").or_else(|| reason("last_error"))),
        },
        (WaitKind::Acknowledgement, "allowed" | "used")
        | (WaitKind::Approval, "approved")
        | (WaitKind::ConnectLink, "completed") => Seen::Allowed,
        (WaitKind::Acknowledgement, "denied")
        | (WaitKind::Approval, "rejected")
        | (WaitKind::ConnectLink, "cancelled") => Seen::Declined,
        _ => Seen::Expired(reason("expiry_reason").or_else(|| reason("last_error"))),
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
    Admission { acknowledgement: Option<&'a str> },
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
                Seen::Hold { .. }
                    if matches!(mode, Mode::TurnEnd) && wait.kind == WaitKind::Approval =>
                {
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
            Mode::Admission { acknowledgement } => step.waits.iter().any(|wait| {
                wait.allowed
                    && (wait.kind == WaitKind::ConnectLink
                        || (wait.kind == WaitKind::Acknowledgement
                            && acknowledgement.is_some_and(|ack| wait.id.as_deref() == Some(ack))))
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
        return Ok(());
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
    if kind == WaitKind::Acknowledgement {
        db.collection::<Document>(ACKS)
            .update_one(
                doc! {"_id": id, "user_id": &chat.user_id},
                doc! {"$set": {"skill_run_id": run_id}},
            )
            .session(session)
            .await?;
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
        if let Seen::Hold { expires_at } = seen(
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
    if let Seen::Hold { expires_at } = seen(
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
    let Some(run) = db
        .collection::<AssistantSkillRun>(RUNS)
        .find_one(doc! {"_id": run_id, "user_id": &ack.user_id, "open": true})
        .session(&mut *session)
        .await?
    else {
        return Ok(());
    };
    let now = Utc::now();
    let mut next = run.clone();
    let mut changed = false;
    for step in next.steps.iter_mut() {
        let Some(index) = step.waits.iter().position(|w| {
            w.kind == WaitKind::Acknowledgement && w.id.as_deref() == Some(ack.id.as_str())
        }) else {
            continue;
        };
        if !matches!(step.state, StepState::Waiting | StepState::Paused) {
            continue;
        }
        changed = true;
        if allow {
            step.waits[index].allowed = true;
            if step.state == StepState::Waiting
                && !step.server_wait_pending()
                && !question_pending(step)
            {
                step.state = StepState::Paused;
            }
        } else {
            fail(step, code::DECLINED, None, now);
        }
    }
    if !changed {
        return Ok(());
    }
    steps::bump(&mut next, now);
    if steps::store(db, Some(&mut *session), &run, &mut next, doc! {}).await? {
        steps::clear_marker(db, Some(session), &next).await?;
    }
    Ok(())
}

/// After a decision commits: metadata-only audit of what it did to the run.
/// Reads only for a card that holds a run step.
pub async fn audit_decision(db: &Database, ack: &AssistantAcknowledgement) {
    let Some(run_id) = ack.skill_run_id.as_deref() else {
        return;
    };
    let Ok(Some(run)) = db
        .collection::<AssistantSkillRun>(RUNS)
        .find_one(doc! {"_id": run_id, "user_id": &ack.user_id})
        .await
    else {
        return;
    };
    let Some(step) = run.steps.iter().find(|step| {
        step.waits.iter().any(|w| {
            w.kind == WaitKind::Acknowledgement && w.id.as_deref() == Some(ack.id.as_str())
        })
    }) else {
        return;
    };
    let mut records = vec![(
        "assistant_skill_step_changed",
        json!({
            "conversation_id": run.conversation_id, "agent_id": run.agent_id,
            "run_id": run.id, "step_id": step.id, "from": StepState::Waiting.as_str(),
            "to": step.state.as_str(), "acknowledgement_id": ack.id,
            "code": step.outcome.as_ref().map(|o| o.code.clone()),
        }),
    )];
    if run.state == crate::models::assistant_skill_run::RunState::Failed {
        records.push((
            "assistant_skill_run_failed",
            json!({
                "conversation_id": run.conversation_id, "agent_id": run.agent_id,
                "card_id": run.card_id, "run_id": run.id, "skill_id": run.skill.skill_id,
                "version": run.skill.version, "steps": run.steps.len(),
                "done": run.steps.iter().filter(|s| steps::finished(s.state)).count(),
                "attempt": run.attempts.max(1),
            }),
        ));
    }
    steps::emit(db, &ack.user_id, None, &records).await;
}
