//! Owner-action events: the durable queue between a human skill-card click
//! and the turn that carries it out. The stored event text is a short
//! neutral sentence (older clients read it, the model sees it as a NyxID
//! notice); the model's instructions for the action are supplied separately
//! in fresh turn input (`notes`), and clients render the message's
//! text-free `skill_actions` marker instead of the text.
//!
//! Only a human route that moved the card in the same transaction, fenced by
//! its idempotency key, writes these events. Exemption from the event-turn
//! loop guards is granted only after re-reading that exact transition, so a
//! forged event of this kind gains nothing.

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
    },
};

const START: &str = "skill-start";
const ATTACH: &str = "skill-attach";
const REFRESH: &str = "skill-refresh";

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

fn prefix(kind: OwnerActionKind) -> Option<&'static str> {
    match kind {
        OwnerActionKind::Started => Some(START),
        OwnerActionKind::AttachRequested => Some(ATTACH),
        OwnerActionKind::RefreshRequested => Some(REFRESH),
        OwnerActionKind::Resumed | OwnerActionKind::Retried => None,
    }
}

/// `skill-start:{card}:{revision}`: unique per human action, so a later
/// action on the same card never collides with an older queued event.
pub fn event_id(kind: OwnerActionKind, card_id: &str, revision: i64) -> String {
    format!(
        "{}:{card_id}:{revision}",
        prefix(kind).expect("card owner actions have an event prefix")
    )
}

/// The card action an event ID names.
pub fn parse(id: &str) -> Option<(OwnerActionKind, &str)> {
    let (prefix, rest) = id.split_once(':')?;
    let kind = match prefix {
        START => OwnerActionKind::Started,
        ATTACH => OwnerActionKind::AttachRequested,
        REFRESH => OwnerActionKind::RefreshRequested,
        _ => return None,
    };
    let (card, revision) = rest.rsplit_once(':')?;
    (uuid::Uuid::parse_str(card).is_ok() && revision.parse::<i64>().is_ok()).then_some((kind, card))
}

pub fn is_owner_action(event: &AgentEvent) -> bool {
    event.kind == EVENT_KIND && parse(&event.id).is_some()
}

pub fn event(kind: OwnerActionKind, card_id: &str, revision: i64) -> AgentEvent {
    let mut event = super::super::assistant_team_service::event(
        EVENT_KIND,
        neutral_text(kind).to_owned(),
        None,
    );
    event.id = event_id(kind, card_id, revision);
    event
}

/// The card transition an owner-action event was queued with, if it is still
/// the card's current pending action.
fn transition_filter(owner: &str, conversation: &str, event: &AgentEvent) -> Option<Document> {
    let (kind, card) = parse(&event.id).filter(|_| event.kind == EVENT_KIND)?;
    let mut filter = doc! {
        "_id": card, "user_id": owner, "conversation_id": conversation,
        "action_event_id": &event.id, "action_key": {"$type": "string"},
    };
    match kind {
        OwnerActionKind::Started => {
            filter.insert("status", CardStatus::Starting.as_str());
        }
        OwnerActionKind::AttachRequested => {
            filter.insert("status", CardStatus::Attaching.as_str());
        }
        OwnerActionKind::RefreshRequested => {
            filter.insert("refresh_pending", true);
        }
        OwnerActionKind::Resumed | OwnerActionKind::Retried => return None,
    }
    Some(filter)
}

/// Whether a queued human skill action is waiting on this thread. Reads only
/// when an event of this kind is queued; never for other threads.
pub async fn pending_owner_action(db: &Database, row: &AssistantConversation) -> AppResult<bool> {
    for event in row.pending_events.iter().filter(|e| is_owner_action(e)) {
        let Some(filter) = transition_filter(&row.user_id, &row.id, event) else {
            continue;
        };
        if db
            .collection::<Document>(CARDS)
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
    let Some(filter) = transition_filter(owner, conversation, event) else {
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
    events
        .retain(|e| !(is_owner_action(e) && parse(&e.id).is_some_and(|(_, card)| card == card_id)));
    before != events.len()
}
