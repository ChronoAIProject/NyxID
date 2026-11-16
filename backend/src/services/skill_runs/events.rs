//! Owner-action events: the durable queue between a human skill-card click
//! and the turn that carries it out. The stored event text is a short
//! neutral sentence (older clients read it, the model sees it as a NyxID
//! notice); the model's instructions for the action are supplied separately
//! in fresh turn input (`notes`), and clients render the message's
//! text-free `skill_actions` marker instead of the text.
//!
//! Only a human route that moved the card (Start, Add & start, Refresh) or
//! set the run's `resume_pending` (Resume, Retry) in the same transaction,
//! fenced by its idempotency key, writes these events. Exemption from the
//! event-turn loop guards is granted only after re-reading that exact
//! transition, so a forged event of this kind gains nothing.

use mongodb::{
    ClientSession, Database,
    bson::{Document, doc},
};

use super::EVENT_KIND;
use crate::{
    errors::AppResult,
    models::{
        assistant_conversation::{AgentEvent, AssistantConversation},
        assistant_skill_card::{
            AssistantSkillCard, COLLECTION_NAME as CARDS, CardStatus, OwnerActionKind,
        },
        assistant_skill_run::{AssistantSkillRun, COLLECTION_NAME as RUNS},
    },
};

const START: &str = "skill-start";
const ATTACH: &str = "skill-attach";
const REFRESH: &str = "skill-refresh";
const RESUME: &str = "skill-resume";
const RETRY: &str = "skill-retry";

/// The stored, owner-visible sentence for each action. No skill text.
pub fn neutral_text(kind: OwnerActionKind) -> &'static str {
    match kind {
        OwnerActionKind::Started => "Started a suggested skill from its card.",
        OwnerActionKind::AttachRequested => {
            "Add & start: adding a suggested skill to this agent, then starting it."
        }
        OwnerActionKind::RefreshRequested => "Asked for a refreshed skill suggestion.",
        OwnerActionKind::Resumed => "Resumed a skill run.",
        OwnerActionKind::Retried => "Retried a skill run.",
    }
}

fn prefix(kind: OwnerActionKind) -> &'static str {
    match kind {
        OwnerActionKind::Started => START,
        OwnerActionKind::AttachRequested => ATTACH,
        OwnerActionKind::RefreshRequested => REFRESH,
        OwnerActionKind::Resumed => RESUME,
        OwnerActionKind::Retried => RETRY,
    }
}

/// Whether an action targets a run (Resume, Retry) rather than a card.
pub fn on_run(kind: OwnerActionKind) -> bool {
    matches!(kind, OwnerActionKind::Resumed | OwnerActionKind::Retried)
}

/// `skill-start:{card}:{revision}` (or `skill-resume:{run}:{revision}`):
/// unique per human action, so a later action on the same card or run never
/// collides with an older queued event.
pub fn event_id(kind: OwnerActionKind, target_id: &str, revision: i64) -> String {
    format!("{}:{target_id}:{revision}", prefix(kind))
}

/// The action an event ID names, and its card (or, for Resume and Retry,
/// run) ID.
pub fn parse(id: &str) -> Option<(OwnerActionKind, &str)> {
    let (prefix, rest) = id.split_once(':')?;
    let kind = match prefix {
        START => OwnerActionKind::Started,
        ATTACH => OwnerActionKind::AttachRequested,
        REFRESH => OwnerActionKind::RefreshRequested,
        RESUME => OwnerActionKind::Resumed,
        RETRY => OwnerActionKind::Retried,
        _ => return None,
    };
    let (card, revision) = rest.rsplit_once(':')?;
    (uuid::Uuid::parse_str(card).is_ok() && revision.parse::<i64>().is_ok()).then_some((kind, card))
}

pub fn is_owner_action(event: &AgentEvent) -> bool {
    event.kind == EVENT_KIND && parse(&event.id).is_some()
}

pub fn event(kind: OwnerActionKind, target_id: &str, revision: i64) -> AgentEvent {
    let mut event = super::super::assistant_team_service::event(
        EVENT_KIND,
        neutral_text(kind).to_owned(),
        None,
    );
    event.id = event_id(kind, target_id, revision);
    event
}

/// The human transition an owner-action event was queued with (collection
/// and filter), if it is still that card's or run's current pending action.
fn transition_filter(
    owner: &str,
    conversation: &str,
    event: &AgentEvent,
) -> Option<(&'static str, Document)> {
    let (kind, target) = parse(&event.id).filter(|_| event.kind == EVENT_KIND)?;
    if on_run(kind) {
        return Some((
            RUNS,
            doc! {
                "_id": target, "user_id": owner, "conversation_id": conversation,
                "resume_pending.event_id": &event.id,
                "resume_pending.key": {"$type": "string"},
            },
        ));
    }
    let mut filter = doc! {
        "_id": target, "user_id": owner, "conversation_id": conversation,
        "action_event_id": &event.id, "action_key": {"$type": "string"},
    };
    match kind {
        OwnerActionKind::Started => {
            filter.insert("status", CardStatus::Starting.as_str());
        }
        OwnerActionKind::AttachRequested => {
            filter.insert("status", CardStatus::Attaching.as_str());
        }
        _ => {
            filter.insert("refresh_pending", true);
        }
    }
    Some((CARDS, filter))
}

/// Whether a queued human skill action is waiting on this thread. Reads only
/// when an event of this kind is queued; never for other threads.
pub async fn pending_owner_action(db: &Database, row: &AssistantConversation) -> AppResult<bool> {
    for event in row.pending_events.iter().filter(|e| is_owner_action(e)) {
        let Some((collection, filter)) = transition_filter(&row.user_id, &row.id, event) else {
            continue;
        };
        if db
            .collection::<Document>(collection)
            .find_one(filter)
            .projection(doc! {"_id": 1})
            .await?
            .is_some()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether an admitted owner-action event is still current (its card or run
/// transition is still pending), read in the admission transaction.
pub async fn is_current_in_session(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
    conversation: &str,
    event: &AgentEvent,
) -> AppResult<bool> {
    let Some((collection, filter)) = transition_filter(owner, conversation, event) else {
        return Ok(false);
    };
    Ok(db
        .collection::<Document>(collection)
        .find_one(filter)
        .projection(doc! {"_id": 1})
        .session(session)
        .await?
        .is_some())
}

/// The run a queued Resume or Retry belongs to, if it is still pending.
pub async fn current_run_in_session(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
    conversation: &str,
    event: &AgentEvent,
) -> AppResult<Option<AssistantSkillRun>> {
    let Some((RUNS, filter)) = transition_filter(owner, conversation, event) else {
        return Ok(None);
    };
    Ok(db
        .collection::<AssistantSkillRun>(RUNS)
        .find_one(filter)
        .session(session)
        .await?)
}

/// The card an admitted owner-action event belongs to, read in the admission
/// transaction. `None`: the action is no longer current (dismissed, stopped,
/// already carried out, or never written by a human route).
pub async fn current_card_in_session(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
    conversation: &str,
    event: &AgentEvent,
) -> AppResult<Option<AssistantSkillCard>> {
    let Some((CARDS, filter)) = transition_filter(owner, conversation, event) else {
        return Ok(None);
    };
    Ok(db
        .collection::<AssistantSkillCard>(CARDS)
        .find_one(filter)
        .session(session)
        .await?)
}

/// Owner-action events of `row` still queued, by ID.
pub fn queued_ids(row: &AssistantConversation) -> Vec<&str> {
    row.pending_events
        .iter()
        .filter(|e| is_owner_action(e))
        .map(|e| e.id.as_str())
        .collect()
}

/// Remove queued owner-action events for `card_id` (Stop, dismissal).
pub fn drop_for_card(events: &mut Vec<AgentEvent>, card_id: &str) -> bool {
    let before = events.len();
    events.retain(|e| {
        !(is_owner_action(e)
            && parse(&e.id).is_some_and(|(kind, card)| !on_run(kind) && card == card_id))
    });
    before != events.len()
}

/// Remove a run's queued Resume or Retry (Stop).
pub fn drop_for_run(events: &mut Vec<AgentEvent>, run_id: &str) -> bool {
    let before = events.len();
    events.retain(|e| {
        !(is_owner_action(e)
            && parse(&e.id).is_some_and(|(kind, run)| on_run(kind) && run == run_id))
    });
    before != events.len()
}
