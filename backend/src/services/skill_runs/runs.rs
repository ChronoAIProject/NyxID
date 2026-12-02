//! Skill-run records: creation (always together with the card moving to
//! `started` and the thread marker), retention and the turn binding rule.

use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use mongodb::{
    ClientSession, Database,
    bson::{self, Document, doc},
};

use crate::{
    errors::{AppError, AppResult},
    models::{
        assistant_conversation::COLLECTION_NAME as CONVERSATIONS,
        assistant_skill_card::{AssistantSkillCard, StartKind},
        assistant_skill_run::{
            AssistantSkillRun, COLLECTION_NAME as RUNS, MAX_PER_THREAD, ResumeKind, ResumePending,
            RunState, RunStep, StepState,
        },
    },
};

/// A new run for `card`, its first step running in `turn_id`.
pub fn new_run(
    card: &AssistantSkillCard,
    run_id: &str,
    turn_id: &str,
    start_kind: StartKind,
    now: DateTime<Utc>,
) -> AssistantSkillRun {
    AssistantSkillRun {
        id: run_id.to_owned(),
        user_id: card.user_id.clone(),
        conversation_id: card.conversation_id.clone(),
        agent_id: card.agent_id.clone(),
        card_id: card.id.clone(),
        skill: card.skill.clone(),
        inherited_pin: card.inherited_pin,
        start_kind,
        state: RunState::Running,
        open: true,
        steps: card
            .outline
            .steps
            .iter()
            .enumerate()
            .map(|(index, step)| RunStep {
                id: step.id.clone(),
                title: step.title.clone(),
                uses: step.uses.clone(),
                asks_you: step.asks_you,
                state: if index == 0 {
                    StepState::Running
                } else {
                    StepState::ToDo
                },
                detail: None,
                outcome: None,
                waits: Vec::new(),
                started_at: (index == 0).then_some(now),
                running_since: (index == 0).then_some(now),
                ended_at: None,
                progress_turn: None,
            })
            .collect(),
        turn_id: Some(turn_id.to_owned()),
        started_turn_id: turn_id.to_owned(),
        turn_ids: vec![turn_id.to_owned()],
        resume_pending: None,
        receipts: Vec::new(),
        attempts: 1,
        pending_detail: None,
        detail_at: None,
        wait_check_at: None,
        revision: 1,
        version: 0,
        created_at: now,
        updated_at: now,
        ended_at: None,
    }
}

/// Whether the thread already has an open run (or a queued resume).
pub async fn open_run_in_session(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
    conversation: &str,
) -> AppResult<Option<AssistantSkillRun>> {
    Ok(db
        .collection::<AssistantSkillRun>(RUNS)
        .find_one(doc! {"user_id": owner, "conversation_id": conversation, "open": true})
        .session(session)
        .await?)
}

/// Insert a run, evicting the thread's oldest finished runs beyond the
/// retention bound, inside the caller's transaction. A concurrent open run
/// is a conflict (unique partial index), never a second run.
pub async fn insert_in_session(
    db: &Database,
    session: &mut ClientSession,
    run: &AssistantSkillRun,
) -> AppResult<()> {
    let runs = db.collection::<AssistantSkillRun>(RUNS);
    let kept = runs
        .count_documents(doc! {"user_id": &run.user_id, "conversation_id": &run.conversation_id})
        .session(&mut *session)
        .await?;
    if kept >= MAX_PER_THREAD {
        let excess = (kept + 1 - MAX_PER_THREAD) as i64;
        let oldest: Vec<Document> = db
            .collection::<Document>(RUNS)
            .find(
                doc! {"user_id": &run.user_id, "conversation_id": &run.conversation_id,
                "open": false},
            )
            .sort(doc! {"created_at": 1, "_id": 1})
            .limit(excess)
            .projection(doc! {"_id": 1})
            .session(&mut *session)
            .await?
            .stream(&mut *session)
            .try_collect()
            .await?;
        let ids: Vec<&str> = oldest
            .iter()
            .filter_map(|d| d.get_str("_id").ok())
            .collect();
        if !ids.is_empty() {
            runs.delete_many(doc! {"_id": {"$in": ids}})
                .session(&mut *session)
                .await?;
        }
    }
    runs.insert_one(run)
        .session(&mut *session)
        .await
        .map_err(|error| {
            if super::super::assistant_team_service::is_duplicate(&error) {
                AppError::Conflict("This thread already has an open skill run".into())
            } else {
                error.into()
            }
        })?;
    Ok(())
}

/// Mark the thread: it has skill activity and this open run. Fenced on the
/// live turn when one is given, so a write racing settlement either lands
/// before the settlement transaction (which then retries with it) or fails.
pub async fn mark_thread_in_session(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
    conversation: &str,
    run_id: Option<&str>,
    live_turn: Option<&str>,
) -> AppResult<()> {
    let mut filter = doc! {"_id": conversation, "user_id": owner};
    if let Some(turn) = live_turn {
        filter.insert("active_turn.turn_id", turn);
        filter.insert("active_turn.stop_requested", doc! {"$ne": true});
    }
    let mut set = doc! {"skill_activity": true};
    if let Some(run) = run_id {
        set.insert("open_skill_run_id", run);
    }
    let marked = db
        .collection::<Document>(CONVERSATIONS)
        .update_one(filter, doc! {"$set": set})
        .session(session)
        .await?;
    if marked.matched_count != 1 {
        return Err(AppError::AssistantTurnRequired);
    }
    Ok(())
}

pub async fn get(
    db: &Database,
    owner: &str,
    conversation: &str,
    run_id: &str,
) -> AppResult<Option<AssistantSkillRun>> {
    Ok(db
        .collection::<AssistantSkillRun>(RUNS)
        .find_one(doc! {"_id": run_id, "user_id": owner, "conversation_id": conversation})
        .await?)
}

/// Runs of a thread for history: those started by the given turns, any open
/// run, and every run changed since the page's earliest message (`since`),
/// so the latest page carries each later change (bounded by retention).
pub async fn for_history(
    db: &Database,
    owner: &str,
    conversation: &str,
    turn_ids: &[String],
    since: Option<DateTime<Utc>>,
) -> AppResult<Vec<AssistantSkillRun>> {
    let mut any = vec![
        doc! {"started_turn_id": {"$in": turn_ids}},
        doc! {"open": true},
    ];
    if let Some(since) = since {
        any.push(doc! {"updated_at": {"$gte": bson::DateTime::from_chrono(since)}});
    }
    Ok(db
        .collection::<AssistantSkillRun>(RUNS)
        .find(doc! {"user_id": owner, "conversation_id": conversation, "$or": any})
        .sort(doc! {"created_at": 1, "_id": 1})
        .limit(MAX_PER_THREAD as i64)
        .await?
        .try_collect()
        .await?)
}

/// What a human Stop, Resume or Retry did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunOutcome {
    Stopped,
    AlreadyEnded,
    Queued,
    AlreadyQueued,
    Stale,
    RunOpen,
    /// The thread's queue holds only work that is never evicted; the run is
    /// unchanged and nothing was queued.
    QueueFull,
    /// A new key at a revision the run has moved past: nothing moved and
    /// nothing was queued; the owner checks the latest state.
    Changed,
}

impl RunOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::AlreadyEnded => "already_ended",
            Self::Queued => "queued",
            Self::AlreadyQueued => "already_queued",
            Self::Stale => "stale",
            Self::RunOpen => "run_open",
            Self::QueueFull => "queue_full",
            Self::Changed => "changed",
        }
    }

    /// The outcome a receipt recorded (`as_str`).
    pub fn from_code(code: &str) -> Option<Self> {
        [
            Self::Stopped,
            Self::AlreadyEnded,
            Self::Queued,
            Self::AlreadyQueued,
            Self::Stale,
            Self::RunOpen,
            Self::QueueFull,
            Self::Changed,
        ]
        .into_iter()
        .find(|outcome| outcome.as_str() == code)
    }
}

/// What a Stop found or committed.
pub struct Stopped {
    /// The bound turn whose stop flag was set in the same transaction; for a
    /// repeated Stop (`repeat`), the turn the cancelled run was bound to last.
    /// The caller runs that turn's transport cancellation, keyed to it.
    pub turn_id: Option<String>,
    /// The run had already been stopped: nothing changed here.
    pub repeat: bool,
    pub audits: Vec<(&'static str, serde_json::Value)>,
}

/// Stop (no flag or readiness needed): in one transaction the run and its
/// running, waiting and paused steps become cancelled, its queued Resume or
/// Retry is dropped, the thread's marker clears and, when the run was bound
/// to a turn, exactly that turn's stop flag is set (fenced on its ID, so a
/// turn that settled and was replaced meanwhile is never touched). Enrolled execution tasks are revoked in the same transaction.
/// The caller then runs the chat Stop's transport
/// cancellation for that turn, best effort. Nothing resumes by itself.
///
/// A run already cancelled returns the turn it was bound to last (`repeat`),
/// so a repeated Stop can rerun that cancellation while the turn is still
/// the conversation's active turn with its stop flag set. `None`: the run had
/// otherwise already ended.
pub async fn stop(
    db: &Database,
    owner: &str,
    conversation: &str,
    run_id: &str,
) -> AppResult<Option<Stopped>> {
    let db_tx = db.clone();
    let (owner, conversation, run_id) =
        (owner.to_owned(), conversation.to_owned(), run_id.to_owned());
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run2(async move |session| {
            let operation: AppResult<Option<Stopped>> = Box::pin(async {
                let Some(run) = db_tx
                    .collection::<AssistantSkillRun>(RUNS)
                    .find_one(doc! {"_id": &run_id, "user_id": &owner,
                    "conversation_id": &conversation})
                    .session(&mut *session)
                    .await?
                else {
                    return Err(AppError::NotFound("Skill run not found".into()));
                };
                if !run.open {
                    return Ok((run.state == RunState::Cancelled).then(|| Stopped {
                        turn_id: run.turn_ids.last().cloned(),
                        repeat: true,
                        audits: Vec::new(),
                    }));
                }
                let now = Utc::now();
                let mut next = run.clone();
                super::steps::fold_pending(&mut next);
                super::steps::cancel(&mut next, now, super::steps::code::STOPPED);
                retire_link_continuations(&db_tx, &mut *session, &run).await?;
                let turn_id = next.turn_id.take();
                if let Some(turn) = turn_id.as_deref() {
                    // Read enrollment from the exact bound turn in this
                    // transaction; settlement/replacement writes the same row.
                    if let Some(row) = db_tx.collection::<crate::models::assistant_conversation::AssistantConversation>(CONVERSATIONS)
                        .find_one_and_update(doc! {"_id": &conversation, "user_id": &owner, "active_turn.turn_id": turn},
                            doc! {"$set": {"active_turn.stop_requested": true}})
                        .session(&mut *session).await? {
                        super::super::execution_permission_dispatch::proposals::fence_retained_settlement(
                            &db_tx, &mut *session, &row,
                        ).await?;
                        super::super::execution_permission_dispatch::tasks::stop_in_session(
                            &db_tx, &mut *session, &row,
                        ).await?;
                    }
                }
                super::steps::bump(&mut next, now);
                if !super::steps::store(&db_tx, Some(&mut *session), &run, &mut next, doc! {}).await? {
                    return Err(AppError::Conflict(
                        "The skill run changed; try Stop again".into(),
                    ));
                }
                let queued = bson::Regex {
                    pattern: format!("^skill-(resume|retry):{}:", next.id),
                    options: String::new(),
                };
                db_tx
                    .collection::<Document>(CONVERSATIONS)
                    .update_one(
                        doc! {"_id": &conversation, "user_id": &owner},
                        doc! {"$pull": {"pending_events": {"kind": super::EVENT_KIND,
                        "id": queued}}},
                    )
                    .session(&mut *session)
                    .await?;
                super::steps::clear_marker(&db_tx, Some(&mut *session), &next).await?;
                let audits = super::steps::audits(&run, &next);
                Ok(Some(Stopped {
                    turn_id,
                    repeat: false,
                    audits,
                }))
            })
            .await;
            super::super::api_key_mutation_service::transaction_result(operation)
        })
        .await
        .map_err(super::super::api_key_mutation_service::map_transaction_error)
}

/// The connect-link watches whose continuations a run cancellation retired (see
/// [`retire_link_watches`]).
#[derive(Debug, Default)]
pub(crate) struct RetiredLinks {
    watch_ids: Vec<String>,
}

impl RetiredLinks {
    /// Whether `event` is a queued wake of one of these watches: durable
    /// `watch:{watch}:{claim}` or fenced legacy `watch:{watch}:legacy`.
    pub(crate) fn wakes(&self, event: &crate::models::assistant_conversation::AgentEvent) -> bool {
        self.watch_ids.iter().any(|watch| {
            event
                .id
                .strip_prefix("watch:")
                .and_then(|rest| rest.strip_prefix(watch.as_str()))
                .is_some_and(|rest| rest.starts_with(':'))
        })
    }
}

/// Every path that cancels a run (its Stop, the Stop of its bound turn, its
/// agent destroyed, its pin gone at admission) retires exactly that run
/// continuation in the cancelling transaction: connect-link watches owned
/// by its `skill_run_id` move from pending/claimed to `retired`, even before
/// wait registration, so a racing claim or publication loses its exact-state
/// predicate. Settled watches keep their final status and diagnostics; only
/// their queued wakes are removed. `run` is the run as read
/// before the cancellation. The caller drops the queued wakes of the returned
/// watches from wherever its transaction keeps the thread's events. The
/// connection itself still completes for the owner; other watches, events
/// and action cards are untouched.
pub(crate) async fn retire_link_watches(
    db: &Database,
    session: &mut ClientSession,
    run: &AssistantSkillRun,
) -> AppResult<RetiredLinks> {
    use crate::models::nyxbot_channel::WATCHES_COLLECTION_NAME as WATCHES;
    let mut filter = doc! {"user_id": &run.user_id, "conversation_id": &run.conversation_id,
    "kind": "connect_link", "skill_run_id": &run.id,
    "status": {"$in": ["pending", "claimed", "done", "failed"]}};
    let watches: Vec<Document> = db
        .collection::<Document>(WATCHES)
        .find(filter.clone())
        .projection(doc! {"_id": 1})
        .session(&mut *session)
        .await?
        .stream(&mut *session)
        .try_collect()
        .await?;
    let watch_ids: Vec<String> = watches
        .iter()
        .filter_map(|watch| watch.get_str("_id").ok().map(str::to_owned))
        .collect();
    if !watch_ids.is_empty() {
        filter.insert("status", doc! {"$in": ["pending", "claimed"]});
        db.collection::<Document>(WATCHES)
            .update_many(
                filter,
                doc! {"$set": {"status": RETIRED_WATCH, "last_error": "skill_run_stopped"}},
            )
            .session(&mut *session)
            .await?;
    }
    Ok(RetiredLinks { watch_ids })
}

/// [`retire_link_watches`] for paths that do not write the conversation
/// themselves: the queued wakes are pulled from it in the same transaction.
pub(crate) async fn retire_link_continuations(
    db: &Database,
    session: &mut ClientSession,
    run: &AssistantSkillRun,
) -> AppResult<()> {
    let retired = retire_link_watches(db, &mut *session, run).await?;
    if retired.watch_ids.is_empty() {
        return Ok(());
    }
    // Watch IDs are UUIDs (no pattern syntax).
    let queued = bson::Regex {
        pattern: format!("^watch:({}):", retired.watch_ids.join("|")),
        options: String::new(),
    };
    db.collection::<Document>(CONVERSATIONS)
        .update_one(
            doc! {"_id": &run.conversation_id, "user_id": &run.user_id},
            doc! {"$pull": {"pending_events": {"id": queued}}},
        )
        .session(session)
        .await?;
    Ok(())
}

/// The status of a watch whose continuation a skill run's Stop retired. No
/// watch worker selects it; its TTL removes it.
pub const RETIRED_WATCH: &str = "retired";

/// Resume and Retry recheck the run's exact pins and the person's access the
/// way Start does. `Some(reason)`: the run can no longer continue as it was.
pub async fn check_pins(
    reader: &impl super::super::agent_skill_service::OrnnReader,
    agent: &crate::models::assistant_agent::AssistantAgent,
    run: &AssistantSkillRun,
) -> AppResult<Option<crate::models::assistant_skill_card::CardOutcome>> {
    use crate::models::assistant_skill_card::CardOutcome;
    if let Some(outcome) = super::pin_outcome(agent, &run.skill) {
        return Ok(Some(outcome));
    }
    match Box::pin(super::super::agent_skill_service::exact_outline(
        reader, &run.skill,
    ))
    .await
    {
        Ok(Some(outline)) => {
            let outline = super::stored_outline(outline);
            let same = outline.steps.len() == run.steps.len()
                && outline
                    .steps
                    .iter()
                    .zip(&run.steps)
                    .all(|(step, ran)| step.id == ran.id && step.title == ran.title);
            Ok((!same).then_some(CardOutcome::OutlineChanged))
        }
        Ok(None) => Ok(Some(CardOutcome::OutlineChanged)),
        Err(super::super::agent_skill_service::PreviewFailure::Mismatch(_)) => {
            Ok(Some(CardOutcome::Unreadable))
        }
        Err(super::super::agent_skill_service::PreviewFailure::Read(error)) => {
            if super::cards::denial(&error) {
                Ok(Some(CardOutcome::AccessLost))
            } else {
                Err(error)
            }
        }
    }
}

/// Queue a human Resume (paused or cancelled run) or Retry (failed run): the
/// run's `resume_pending` (fenced by the idempotency key) and its owner-action
/// event commit together; the run counts as open so no other run starts
/// meanwhile. The caller wakes the thread.
pub async fn queue_resume(
    db: &Database,
    run: &AssistantSkillRun,
    kind: ResumeKind,
    key: &str,
) -> AppResult<RunOutcome> {
    let action = match kind {
        ResumeKind::Resume => crate::models::assistant_skill_card::OwnerActionKind::Resumed,
        ResumeKind::Retry => crate::models::assistant_skill_card::OwnerActionKind::Retried,
    };
    let event = super::events::event(action, &run.id, run.revision + 1);
    let now = Utc::now();
    let db_tx = db.clone();
    let before = run.clone();
    let key = key.to_owned();
    #[cfg(test)]
    let mut first = true;
    let mut session = db.client().start_session().await?;
    let queued = session
        .start_transaction()
        .and_run2(async move |session| {
            #[cfg(test)]
            let pause = std::mem::replace(&mut first, false);
            let operation: AppResult<bool> = Box::pin(async {
                let Some(current) = db_tx
                    .collection::<AssistantSkillRun>(RUNS)
                    .find_one(doc! {"_id": &before.id, "user_id": &before.user_id,
                    "conversation_id": &before.conversation_id})
                    .session(&mut *session)
                    .await?
                else {
                    return Ok(false);
                };
                if current.revision != before.revision {
                    return Ok(false);
                }
                #[cfg(test)]
                if pause {
                    super::super::durable_wake_tests::after("skill_run_resume_read").await;
                }
                let mut next = current.clone();
                next.resume_pending = Some(ResumePending {
                    key: key.to_owned(),
                    kind,
                    event_id: event.id.clone(),
                });
                next.receipts = crate::models::assistant_skill_card::with_receipt(
                    &current.receipts,
                    crate::models::assistant_skill_card::ActionReceipt {
                        key: key.to_owned(),
                        kind: match kind {
                            ResumeKind::Resume => {
                                crate::models::assistant_skill_card::ReceiptKind::Resume
                            }
                            ResumeKind::Retry => {
                                crate::models::assistant_skill_card::ReceiptKind::Retry
                            }
                        },
                        outcome: RunOutcome::Queued.as_str().to_owned(),
                    },
                );
                super::steps::bump(&mut next, now);
                if !super::steps::store(
                    &db_tx,
                    Some(&mut *session),
                    &current,
                    &mut next,
                    doc! {"resume_pending": {"$exists": false}},
                )
                .await?
                {
                    return Ok(false);
                }
                super::cards::queue_event_in_session(
                    &db_tx,
                    session,
                    &before.user_id,
                    &before.conversation_id,
                    &event,
                )
                .await?;
                // Pressing Resume or Retry is an app interaction: a later
                // answer belongs in the app.
                db_tx
                    .collection::<Document>(CONVERSATIONS)
                    .update_one(
                        doc! {"_id": &before.conversation_id, "user_id": &before.user_id},
                        doc! {"$set": {"skill_activity": true, "open_skill_run_id": &before.id,
                        "reply_channel": bson::Bson::Null}},
                    )
                    .session(&mut *session)
                    .await?;
                Ok(true)
            })
            .await;
            super::super::api_key_mutation_service::transaction_result(operation)
        })
        .await
        .map_err(super::super::api_key_mutation_service::map_transaction_error);
    match queued {
        Ok(true) => Ok(RunOutcome::Queued),
        // The run moved since the owner's revision was checked.
        Ok(false) => Ok(RunOutcome::Changed),
        Err(AppError::DatabaseError(error))
            if super::super::assistant_team_service::is_duplicate(&error) =>
        {
            Ok(RunOutcome::RunOpen)
        }
        Err(error) if super::cards::is_queue_full(&error) => Ok(RunOutcome::QueueFull),
        Err(error) => Err(error),
    }
}
