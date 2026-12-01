//! The run and step state machine (#2331 Part 3).
//!
//! Every write is a compare-and-set on the run's revision; a visible change
//! raises it by one. Only the live turn the run is bound to, of the agent
//! that owns it, in the same thread, may update it. What the server sees wins
//! over what the agent reports: while a server-observed wait holds a step the
//! agent may change only its detail. Detail-only updates are coalesced: one
//! becomes visible at most once per run per [`DETAIL_WINDOW_MS`] on the
//! leading edge; a later one in the window is held in `pending_detail` and
//! flushed when the window ends.

use chrono::{DateTime, Duration, Utc};
use mongodb::{
    ClientSession, Database,
    bson::{self, Document, doc},
};
use serde_json::{Value, json};

use super::cards::refusal;
use crate::{
    errors::{AppError, AppResult},
    models::{
        assistant_conversation::COLLECTION_NAME as CONVERSATIONS,
        assistant_skill_run::{
            AssistantSkillRun, COLLECTION_NAME as RUNS, MAX_WAITS, PendingDetail, RunState,
            StepOutcome, StepState, StepWait, WaitKind,
        },
    },
    services::assistant_acknowledgement_service::ChatAuthority,
};

/// Detail-only updates become visible at most once per run per window.
pub const DETAIL_WINDOW_MS: i64 = 2_000;
pub const MAX_DETAIL_CHARS: usize = 80;
/// Compare-and-set attempts before a racing update gives up.
const WRITE_ATTEMPTS: usize = 5;
/// How often a pending connect-link wait is re-read without a hook.
const CONNECT_RECHECK_SECS: i64 = 60;

/// Fixed step outcome codes; clients translate them. `reason` carries an
/// existing server reason code where there is one.
pub mod code {
    pub const DECLINED: &str = "declined";
    pub const EXPIRED: &str = "expired";
    pub const TURN_FAILED: &str = "turn_failed";
    pub const TURN_LOST: &str = "turn_lost";
    pub const STOPPED: &str = "stopped";
    pub const AGENT_UNAVAILABLE: &str = "agent_unavailable";
    pub const REPORTED: &str = "reported_failed";
    /// Reason for a proxy approval still pending when its turn ended.
    pub const APPROVAL_WAIT_TIMED_OUT: &str = "approval_wait_timed_out";
}

pub fn window() -> Duration {
    Duration::milliseconds(DETAIL_WINDOW_MS)
}

pub fn finished(state: StepState) -> bool {
    matches!(state, StepState::Done | StepState::Skipped)
}

pub fn terminal(state: RunState) -> bool {
    matches!(
        state,
        RunState::Done | RunState::Failed | RunState::Cancelled
    )
}

/// The first step that is neither done nor skipped.
pub fn first_unfinished(run: &AssistantSkillRun) -> Option<usize> {
    run.steps.iter().position(|step| !finished(step.state))
}

pub fn outcome(code: &str, reason: Option<&str>) -> Option<StepOutcome> {
    Some(StepOutcome {
        code: code.into(),
        reason: reason.map(str::to_owned),
    })
}

/// Derive the run from its steps after any change: done when every step is
/// done or skipped, else failed when one failed, else waiting, running or
/// paused by its steps. `cancelled` is only ever set explicitly.
pub fn derive(run: &mut AssistantSkillRun, now: DateTime<Utc>) {
    if run.state != RunState::Cancelled {
        let any = |state: StepState| run.steps.iter().any(|step| step.state == state);
        run.state = if run.steps.iter().all(|step| finished(step.state)) {
            RunState::Done
        } else if any(StepState::Failed) {
            RunState::Failed
        } else if any(StepState::Waiting) {
            RunState::Waiting
        } else if any(StepState::Running) {
            RunState::Running
        } else {
            RunState::Paused
        };
    }
    run.open = !terminal(run.state) || run.resume_pending.is_some();
    if terminal(run.state) {
        run.ended_at = Some(run.ended_at.unwrap_or(now));
        run.wait_check_at = None;
    } else {
        run.ended_at = None;
        run.wait_check_at = run
            .steps
            .iter()
            .flat_map(|step| step.waits.iter())
            .filter(|wait| wait.server() && wait.pending())
            .map(|wait| {
                let recheck = now + Duration::seconds(CONNECT_RECHECK_SECS);
                match (wait.kind, wait.expires_at) {
                    (WaitKind::ConnectLink, Some(at)) => at.min(recheck),
                    (_, Some(at)) => at,
                    (_, None) => recheck,
                }
            })
            .min();
    }
}

/// Plain single-line text of at most [`MAX_DETAIL_CHARS`]: control
/// characters become spaces and runs of whitespace collapse.
pub fn sanitize_detail(text: &str) -> Option<String> {
    let line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let bounded: String = line.chars().take(MAX_DETAIL_CHARS).collect();
    (!bounded.is_empty()).then_some(bounded)
}

/// A `nyxid__skill_step` call.
pub struct StepRequest {
    pub run_id: String,
    pub step_id: String,
    pub status: StepState,
    pub detail: Option<String>,
}

/// The statuses an agent may set: running, waiting (a question it asks),
/// done, skipped and failed.
pub fn parse_request(args: &Value) -> Result<StepRequest, Value> {
    let status = match args["status"].as_str() {
        Some("running") => StepState::Running,
        Some("waiting") => StepState::Waiting,
        Some("done") => StepState::Done,
        Some("skipped") => StepState::Skipped,
        Some("failed") => StepState::Failed,
        _ => {
            return Err(refusal(
                "invalid_status",
                "status must be running, waiting (a question you asked the owner), done, skipped or failed.",
            ));
        }
    };
    Ok(StepRequest {
        run_id: args["run_id"].as_str().unwrap_or_default().to_owned(),
        step_id: args["step_id"].as_str().unwrap_or_default().to_owned(),
        status,
        detail: args["detail"].as_str().and_then(sanitize_detail),
    })
}

fn question() -> StepWait {
    StepWait {
        kind: WaitKind::Question,
        id: None,
        expires_at: None,
        allowed: false,
    }
}

/// Keep at most [`MAX_WAITS`] waits, dropping resolved ones first.
pub fn push_wait(waits: &mut Vec<StepWait>, wait: StepWait) {
    if waits.iter().any(|w| w.kind == wait.kind && w.id == wait.id) {
        return;
    }
    while waits.len() >= MAX_WAITS {
        match waits.iter().position(|w| !w.pending()) {
            Some(index) => {
                waits.remove(index);
            }
            None => {
                waits.remove(0);
            }
        }
    }
    waits.push(wait);
}

/// Apply an agent status change to `run`. Ordering: a step becomes running,
/// waiting, done or skipped only when every earlier step is done or skipped,
/// and at most one step is running or waiting at a time.
fn apply_status(
    run: &mut AssistantSkillRun,
    index: usize,
    status: StepState,
    detail: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(), Value> {
    let current = run.steps[index].state;
    let allowed = match status {
        StepState::Running => matches!(
            current,
            StepState::ToDo | StepState::Paused | StepState::Waiting
        ),
        StepState::Waiting => current == StepState::Running,
        StepState::Done | StepState::Skipped => matches!(
            current,
            StepState::ToDo | StepState::Running | StepState::Paused | StepState::Waiting
        ),
        StepState::Failed => matches!(
            current,
            StepState::Running | StepState::Paused | StepState::Waiting
        ),
        _ => false,
    };
    if !allowed {
        return Err(refusal(
            "invalid_status",
            &format!(
                "A {} step cannot become {}. Done and skipped steps never change; a failed step continues only after the owner presses Retry.",
                current.as_str(),
                status.as_str()
            ),
        ));
    }
    let ordered =
        status == StepState::Failed || run.steps[..index].iter().all(|step| finished(step.state));
    let alone = !matches!(status, StepState::Running | StepState::Waiting)
        || run.steps.iter().enumerate().all(|(other, step)| {
            other == index || !matches!(step.state, StepState::Running | StepState::Waiting)
        });
    if !ordered || !alone {
        return Err(refusal(
            "step_order",
            "Steps go in order: finish (done or skipped) every earlier step first, and work on one step at a time.",
        ));
    }
    let step = &mut run.steps[index];
    match status {
        StepState::Running => {
            step.started_at = Some(step.started_at.unwrap_or(now));
            if current != StepState::Running {
                step.running_since = Some(now);
            }
            step.waits.retain(StepWait::server);
            step.ended_at = None;
            step.outcome = None;
        }
        StepState::Waiting => push_wait(&mut step.waits, question()),
        StepState::Done | StepState::Skipped => {
            // The live line ends with the step; a detail sent with the
            // status (below) is its final line.
            step.waits.retain(StepWait::server);
            step.ended_at = Some(now);
            step.detail = None;
        }
        StepState::Failed => {
            step.waits.retain(StepWait::server);
            step.ended_at = Some(now);
            step.outcome = outcome(code::REPORTED, None);
        }
        _ => {}
    }
    step.state = status;
    if let Some(detail) = detail {
        step.detail = Some(detail.to_owned());
    }
    Ok(())
}

/// Make a held detail visible on its step, unless the step finished.
pub(crate) fn fold_pending(run: &mut AssistantSkillRun) -> bool {
    let Some(pending) = run.pending_detail.take() else {
        return false;
    };
    if let Some(step) = run
        .steps
        .iter_mut()
        .find(|step| step.id == pending.step_id && !finished(step.state))
    {
        step.detail = Some(pending.text);
        return true;
    }
    false
}

/// Stop (`code::STOPPED`) or a destroyed agent: the run and its running,
/// waiting and paused steps are cancelled (not failed); to-do steps stay for
/// a later Resume.
pub fn cancel(run: &mut AssistantSkillRun, now: DateTime<Utc>, reason: &str) {
    run.state = RunState::Cancelled;
    run.resume_pending = None;
    for step in run.steps.iter_mut().filter(|step| {
        matches!(
            step.state,
            StepState::Running | StepState::Waiting | StepState::Paused
        )
    }) {
        step.state = StepState::Cancelled;
        step.outcome = outcome(reason, None);
        step.ended_at = Some(now);
    }
}

/// The run's exact pin is no longer attached and enabled (`reason` is
/// `pin_changed`, `pin_removed` or `pin_disabled`): cancelled as by Stop, and
/// when no step was under way the first unfinished to-do step carries the
/// reason, so the checklist always says why it ended.
pub fn cancel_unpinned(run: &mut AssistantSkillRun, now: DateTime<Utc>, reason: &str) {
    cancel(run, now, reason);
    let shown = run
        .steps
        .iter()
        .any(|step| step.outcome.as_ref().is_some_and(|o| o.code == reason));
    if !shown
        && let Some(index) = first_unfinished(run)
        && run.steps[index].state == StepState::ToDo
    {
        let step = &mut run.steps[index];
        step.state = StepState::Cancelled;
        step.outcome = outcome(reason, None);
        step.ended_at = Some(now);
    }
}

/// Resume or Retry: the first unfinished step runs again (done and skipped
/// steps stay; its first `started_at` is kept for the duplicate fence) and
/// later unfinished steps return to to-do.
pub fn restart(run: &mut AssistantSkillRun, now: DateTime<Utc>) {
    run.state = RunState::Running;
    let Some(first) = first_unfinished(run) else {
        return;
    };
    for (index, step) in run.steps.iter_mut().enumerate().skip(first) {
        if finished(step.state) {
            continue;
        }
        step.outcome = None;
        step.ended_at = None;
        step.waits.clear();
        step.detail = None;
        step.progress_turn = None;
        if index == first {
            step.state = StepState::Running;
            step.started_at = Some(step.started_at.unwrap_or(now));
            step.running_since = Some(now);
        } else {
            step.state = StepState::ToDo;
        }
    }
}

/// The bound turn ended (after its waits were reconciled). A failed or lost
/// turn fails the running step; a normal end pauses it. A step waiting for
/// the owner keeps waiting. Nothing is left running.
pub fn turn_ended(run: &mut AssistantSkillRun, error: Option<&str>, now: DateTime<Utc>) {
    for step in run
        .steps
        .iter_mut()
        .filter(|step| step.state == StepState::Running)
    {
        match error {
            Some(error) => {
                step.state = StepState::Failed;
                step.outcome = outcome(
                    if error == "turn_lost" {
                        code::TURN_LOST
                    } else {
                        code::TURN_FAILED
                    },
                    None,
                );
                step.ended_at = Some(now);
            }
            None => step.state = StepState::Paused,
        }
    }
}

/// Match old documents whose default internal version has not yet been stored.
pub(crate) fn match_version(filter: &mut Document, version: i64) {
    filter.insert(
        "version",
        if version == 0 {
            bson::Bson::Document(doc! {"$in": [0_i64, bson::Bson::Null]})
        } else {
            bson::Bson::Int64(version)
        },
    );
}

/// Store a visible change: the whole run, fenced on its internal version,
/// visible revision and `fence`. The live stream sees the changed revision.
pub(crate) async fn store(
    db: &Database,
    session: Option<&mut ClientSession>,
    before: &AssistantSkillRun,
    after: &mut AssistantSkillRun,
    fence: Document,
) -> AppResult<bool> {
    let mut filter = doc! {"_id": &before.id, "user_id": &before.user_id,
    "revision": before.revision};
    match_version(&mut filter, before.version);
    after.version = before.version + 1;
    filter.extend(fence);
    let runs = db.collection::<AssistantSkillRun>(RUNS);
    let replace = runs.replace_one(filter, after);
    let result = match session {
        Some(session) => replace.session(session).await?,
        None => replace.await?,
    };
    Ok(result.modified_count == 1)
}

/// [`store`] a visible change that may end the run; when it does, the
/// thread's marker clears in the same transaction. Retry and Resume reuse the
/// run's ID and set the marker again, so a separate, later clear could erase
/// the marker of the next attempt and leave its step running unattended.
pub(crate) async fn store_ending(
    db: &Database,
    before: &AssistantSkillRun,
    after: &mut AssistantSkillRun,
    fence: Document,
) -> AppResult<bool> {
    if after.open {
        return store(db, None, before, after, fence).await;
    }
    after.version = before.version + 1;
    let context = (db.clone(), before.clone(), after.clone(), fence);
    super::super::transaction_service::run_db_only(
        db,
        &context,
        |session, (db, before, after, fence)| {
            Box::pin(async move {
                let mut next = after.clone();
                if !store(db, Some(&mut *session), before, &mut next, fence.clone()).await? {
                    return Ok(false);
                }
                #[cfg(test)]
                crate::services::durable_wake_tests::after("skill_run_ended_stored").await;
                clear_marker(db, Some(session), after).await?;
                Ok(true)
            })
        },
    )
    .await
}

/// Prepare `next` for a visible write.
pub fn bump(next: &mut AssistantSkillRun, now: DateTime<Utc>) {
    next.revision += 1;
    next.updated_at = now;
    derive(next, now);
}

/// Clear the thread's open-run marker once its run has ended.
pub(crate) async fn clear_marker(
    db: &Database,
    session: Option<&mut ClientSession>,
    run: &AssistantSkillRun,
) -> AppResult<()> {
    if run.open {
        return Ok(());
    }
    let conversations = db.collection::<Document>(CONVERSATIONS);
    let update = conversations.update_one(
        doc! {"_id": &run.conversation_id, "user_id": &run.user_id,
        "open_skill_run_id": &run.id},
        doc! {"$set": {"open_skill_run_id": bson::Bson::Null}},
    );
    match session {
        Some(session) => update.session(session).await?,
        None => update.await?,
    };
    Ok(())
}

/// Metadata-only audit records for what changed between two versions of a
/// run: step status changes, and the run ending (completed, failed,
/// cancelled). Identifiers, states, codes and counts only.
pub fn audits(before: &AssistantSkillRun, after: &AssistantSkillRun) -> Vec<(&'static str, Value)> {
    let mut records = Vec::new();
    for (old, new) in before.steps.iter().zip(&after.steps) {
        if old.state != new.state {
            records.push((
                "assistant_skill_step_changed",
                json!({
                    "conversation_id": after.conversation_id, "agent_id": after.agent_id,
                    "run_id": after.id, "step_id": new.id,
                    "from": old.state.as_str(), "to": new.state.as_str(),
                    "code": new.outcome.as_ref().map(|o| o.code.clone()),
                    "reason": new.outcome.as_ref().and_then(|o| o.reason.clone()),
                }),
            ));
        }
    }
    if before.state != after.state && terminal(after.state) {
        let event = match after.state {
            RunState::Done => "assistant_skill_run_completed",
            RunState::Failed => "assistant_skill_run_failed",
            _ => "assistant_skill_run_cancelled",
        };
        records.push((
            event,
            json!({
                "conversation_id": after.conversation_id, "agent_id": after.agent_id,
                "card_id": after.card_id, "run_id": after.id,
                "skill_id": after.skill.skill_id, "version": after.skill.version,
                "steps": after.steps.len(),
                "done": after.steps.iter().filter(|s| finished(s.state)).count(),
                "attempt": after.attempts.max(1),
            }),
        ));
    }
    records
}

pub async fn emit(
    db: &Database,
    owner: &str,
    api_key: Option<&str>,
    records: &[(&'static str, Value)],
) {
    for (event, data) in records {
        super::audit(db, owner, api_key, event, data.clone()).await;
    }
}

/// What an accepted agent update did.
pub struct Applied {
    pub run: AssistantSkillRun,
    /// A step began running with this update (for the chat progress line).
    pub started: Option<usize>,
    /// A held detail waits for this flush time on the accepting replica.
    pub flush_at: Option<DateTime<Utc>>,
    pub audits: Vec<(&'static str, Value)>,
}

/// `nyxid__skill_step`: the bound live turn of the run's own agent updates
/// one step. Refusals use fixed codes the model can act on.
pub async fn agent_update(
    db: &Database,
    chat: &ChatAuthority,
    request: &StepRequest,
) -> AppResult<Result<Applied, Value>> {
    let turn = chat
        .turn_id
        .as_deref()
        .ok_or(AppError::AssistantTurnRequired)?;
    for _attempt in 0..WRITE_ATTEMPTS {
        let now = Utc::now();
        let run = super::runs::get(db, &chat.user_id, &chat.conversation_id, &request.run_id)
            .await?
            .filter(|run| run.agent_id == chat.agent_id);
        let Some(run) = run else {
            return Ok(Err(refusal(
                "run_not_found",
                "No skill run of yours with that run_id in this thread. Use the run_id from this thread's skill run.",
            )));
        };
        if !run.open || terminal(run.state) {
            return Ok(Err(refusal(
                "run_finished",
                "This skill run has ended. It continues only if the owner presses Resume or Retry.",
            )));
        }
        if run.turn_id.as_deref() != Some(turn) {
            return Ok(Err(refusal(
                "run_not_bound",
                "This skill run is not attached to this turn, so it cannot be updated from here.",
            )));
        }
        let Some(index) = run.steps.iter().position(|s| s.id == request.step_id) else {
            return Ok(Err(refusal(
                "step_not_found",
                "No such step in this run. Use a step_id from the run's checklist.",
            )));
        };
        let current = run.steps[index].state;
        if finished(current) || matches!(current, StepState::Failed | StepState::Cancelled) {
            return Ok(Err(refusal(
                "invalid_status",
                "This step has ended and never changes.",
            )));
        }
        let mut next = run.clone();
        let status_change = request.status != current;
        if status_change && run.steps[index].server_wait_pending() {
            return Ok(Err(refusal(
                "step_wait_pending",
                "NyxID is waiting for the owner on this step (an action card, approval or connection link). Only its detail can change until that is decided.",
            )));
        }
        let mut flush_at = None;
        let visible = if status_change {
            fold_pending(&mut next);
            if let Err(refused) = apply_status(
                &mut next,
                index,
                request.status,
                request.detail.as_deref(),
                now,
            ) {
                return Ok(Err(refused));
            }
            if request.detail.is_some() {
                next.detail_at = Some(now);
            }
            true
        } else if let Some(text) = request.detail.clone() {
            if next.detail_at.is_none_or(|at| now - at >= window()) {
                fold_pending(&mut next);
                next.steps[index].detail = Some(text);
                next.detail_at = Some(now);
                true
            } else {
                if run.pending_detail.is_none() {
                    flush_at = next.detail_at.map(|at| at + window());
                }
                next.pending_detail = Some(PendingDetail {
                    step_id: request.step_id.clone(),
                    text,
                    at: now,
                });
                false
            }
        } else {
            return Ok(Ok(Applied {
                run,
                started: None,
                flush_at: None,
                audits: Vec::new(),
            }));
        };
        #[cfg(test)]
        if _attempt == 0 {
            crate::services::durable_wake_tests::after("skill_run_step_read").await;
        }
        let fence = doc! {"agent_id": &chat.agent_id, "turn_id": turn, "open": true};
        let stored = if visible {
            bump(&mut next, now);
            store_ending(db, &run, &mut next, fence).await?
        } else {
            let mut filter = doc! {"_id": &run.id, "user_id": &run.user_id,
            "revision": run.revision};
            match_version(&mut filter, run.version);
            filter.extend(fence);
            db.collection::<Document>(RUNS)
                .update_one(
                    filter,
                    doc! {"$set": {"pending_detail": bson::to_bson(&next.pending_detail)
                    .map_err(|_| AppError::Internal("Invalid skill run detail".into()))?}, "$inc": {"version": 1_i64}},
                )
                .await?
                .modified_count
                == 1
        };
        if !stored {
            continue;
        }
        next.version = run.version + 1;
        let started = (status_change
            && request.status == StepState::Running
            && current != StepState::Running)
            .then_some(index);
        let audits = audits(&run, &next);
        return Ok(Ok(Applied {
            run: next,
            started,
            flush_at,
            audits,
        }));
    }
    Err(AppError::Conflict(
        "The skill run changed while updating; send the step update again".into(),
    ))
}

/// Claim the chat progress line of the step at `index`, which started in
/// `turn`: once per step per turn, and only while the run is still at the
/// revision that started it (an invisible write: no revision change).
pub async fn claim_progress(
    db: &Database,
    run: &AssistantSkillRun,
    index: usize,
    turn: &str,
) -> AppResult<bool> {
    let Some(step) = run.steps.get(index) else {
        return Ok(false);
    };
    Ok(db
        .collection::<Document>(RUNS)
        .update_one(
            doc! {"_id": &run.id, "revision": run.revision,
            format!("steps.{index}.id"): &step.id,
            format!("steps.{index}.progress_turn"): {"$ne": turn}},
            doc! {"$set": {format!("steps.{index}.progress_turn"): turn}, "$inc": {"version": 1_i64}},
        )
        .await?
        .modified_count
        == 1)
}

/// Make a held detail visible (the trailing edge of the coalescing window).
/// A compare-and-set on the revision and the exact held update, so a newer
/// visible write that already folded it wins. Returns whether it flushed.
pub async fn flush(db: &Database, owner: &str, run_id: &str) -> AppResult<bool> {
    for _ in 0..WRITE_ATTEMPTS {
        let run = db
            .collection::<AssistantSkillRun>(RUNS)
            .find_one(doc! {"_id": run_id, "user_id": owner, "open": true})
            .await?;
        let Some(run) = run else {
            return Ok(false);
        };
        let Some(pending) = run.pending_detail.clone() else {
            return Ok(false);
        };
        let now = Utc::now();
        let mut next = run.clone();
        fold_pending(&mut next);
        next.detail_at = Some(now);
        bump(&mut next, now);
        if store(
            db,
            None,
            &run,
            &mut next,
            doc! {"open": true, "pending_detail.at": bson::DateTime::from_chrono(pending.at)},
        )
        .await?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Sweep backstop: flush held details whose window ended (a replica that
/// accepted them stopped before its own flush).
pub async fn flush_due(db: &Database, limit: i64) -> AppResult<()> {
    use futures::TryStreamExt;
    let due = bson::DateTime::from_chrono(Utc::now() - window());
    let held: Vec<Document> = db
        .collection::<Document>(RUNS)
        .find(doc! {"pending_detail.at": {"$lte": due}})
        .projection(doc! {"_id": 1, "user_id": 1})
        .limit(limit)
        .await?
        .try_collect()
        .await?;
    for run in held {
        if let (Ok(id), Ok(owner)) = (run.get_str("_id"), run.get_str("user_id")) {
            flush(db, owner, id).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn details_are_plain_single_lines_of_at_most_eighty_characters() {
        assert_eq!(
            sanitize_detail("  reading\n3 of\t5   pages \u{7}").as_deref(),
            Some("reading 3 of 5 pages")
        );
        assert_eq!(sanitize_detail(" \n\t ").as_deref(), None);
        let long = "研".repeat(100);
        assert_eq!(sanitize_detail(&long).unwrap().chars().count(), 80);
    }
}
