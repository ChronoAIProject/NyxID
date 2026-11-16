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
            AssistantSkillRun, COLLECTION_NAME as RUNS, MAX_PER_THREAD, MAX_TURN_IDS, RunState,
            RunStep, StepState,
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
                ended_at: None,
            })
            .collect(),
        turn_id: Some(turn_id.to_owned()),
        started_turn_id: turn_id.to_owned(),
        turn_ids: vec![turn_id.to_owned()],
        resume_pending: None,
        revision: 1,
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

/// Binding rule: an eligible owner turn admitted with the flag on and the
/// fleet ready becomes the only turn allowed to update the thread's open
/// run. A turn admitted while the flag is off never binds, so it cannot
/// update the run. Binding is not a visible change: no revision bump.
pub async fn bind_in_session(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
    conversation: &str,
    run_id: &str,
    turn_id: &str,
) -> AppResult<bool> {
    let run = db
        .collection::<AssistantSkillRun>(RUNS)
        .find_one(
            doc! {"_id": run_id, "user_id": owner, "conversation_id": conversation,
            "open": true},
        )
        .session(&mut *session)
        .await?;
    let Some(run) = run else {
        return Ok(false);
    };
    let mut turn_ids = run.turn_ids.clone();
    if !turn_ids.iter().any(|id| id == turn_id) {
        turn_ids.push(turn_id.to_owned());
    }
    let excess = turn_ids.len().saturating_sub(MAX_TURN_IDS);
    turn_ids.drain(..excess);
    let previous = run
        .turn_id
        .as_deref()
        .map_or(bson::Bson::Null, |t| t.into());
    Ok(db
        .collection::<Document>(RUNS)
        .update_one(
            doc! {"_id": run_id, "turn_id": previous, "open": true},
            doc! {"$set": {"turn_id": turn_id, "turn_ids": turn_ids}},
        )
        .session(session)
        .await?
        .modified_count
        == 1)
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

/// Runs of a thread for history: those started by the given turns plus any
/// open run (bounded by retention).
pub async fn for_history(
    db: &Database,
    owner: &str,
    conversation: &str,
    turn_ids: &[String],
) -> AppResult<Vec<AssistantSkillRun>> {
    Ok(db
        .collection::<AssistantSkillRun>(RUNS)
        .find(
            doc! {"user_id": owner, "conversation_id": conversation, "$or": [
                {"started_turn_id": {"$in": turn_ids}}, {"open": true},
            ]},
        )
        .sort(doc! {"created_at": 1, "_id": 1})
        .limit(MAX_PER_THREAD as i64)
        .await?
        .try_collect()
        .await?)
}
