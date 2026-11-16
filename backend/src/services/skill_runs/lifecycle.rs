//! Card exits at turn settlement and in the assistant sweep. No card is
//! left in `starting` or `attaching`: every exit has a fixed outcome code.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use mongodb::{
    ClientSession, Database,
    bson::{self, Document, doc},
};

use super::{cards, events};
use crate::{
    errors::AppResult,
    models::{
        assistant_acknowledgement::{AssistantAcknowledgement, COLLECTION_NAME as ACKS},
        assistant_agent::{AssistantAgent, COLLECTION_NAME as AGENTS},
        assistant_conversation::{
            ActiveTurn, AssistantConversation, COLLECTION_NAME as CONVERSATIONS,
        },
        assistant_skill_card::{
            AssistantSkillCard, AttachAttempt, COLLECTION_NAME as CARDS, CardOutcome, CardStatus,
        },
        assistant_skill_run::COLLECTION_NAME as RUNS,
    },
};

/// Records read per walk and tick.
pub(crate) const SWEEP_LIMIT: i64 = 100;

/// Where an Add & start owner card stands.
enum CardDecision {
    Pending,
    Denied,
    Expired,
    /// Allowed (or used) at `decided_at`; consumable until `expires_at`.
    Allowed {
        decided_at: Option<DateTime<Utc>>,
        expires_at: DateTime<Utc>,
    },
}

fn decision(ack: Option<&AssistantAcknowledgement>, now: DateTime<Utc>) -> CardDecision {
    let Some(ack) = ack else {
        return CardDecision::Expired;
    };
    match ack.status.as_str() {
        "pending" if ack.expires_at > now => CardDecision::Pending,
        "denied" => CardDecision::Denied,
        "allowed" | "used" => CardDecision::Allowed {
            decided_at: ack.decided_at,
            expires_at: ack.expires_at,
        },
        _ => CardDecision::Expired,
    }
}

/// Turn settlement (and the admission reclaim of a lost turn), inside the
/// settlement transaction. `row` is the conversation settlement writes back,
/// so queued events dropped here are dropped with the commit.
pub(crate) async fn settle_in_session(
    db: &Database,
    session: &mut ClientSession,
    row: &mut AssistantConversation,
    turn: &ActiveTurn,
    error: Option<&str>,
) -> AppResult<()> {
    if !row.skill_activity {
        return Ok(());
    }
    let pending: Vec<AssistantSkillCard> = db
        .collection::<AssistantSkillCard>(CARDS)
        .find(doc! {"user_id": &row.user_id, "conversation_id": &row.id,
        "$or": [{"active": true}, {"refresh_pending": true}]})
        .session(&mut *session)
        .await?
        .stream(&mut *session)
        .try_collect()
        .await?;
    let now = Utc::now();
    for card in pending {
        // Stop drops queued follow-on work: nothing resumes automatically.
        if error == Some("cancelled") {
            events::drop_for_card(&mut row.pending_events, &card.id);
            if card.status.active() {
                cards::exit_in_session(db, session, &card, CardOutcome::Stopped).await?;
            } else {
                cards::transition(
                    db,
                    Some(&mut *session),
                    &card,
                    doc! {"refresh_pending": false, "action_event_id": bson::Bson::Null},
                )
                .await?;
            }
            continue;
        }
        if card.status != CardStatus::Attaching {
            // A queued Start or Refresh waits for the thread's next turn.
            continue;
        }
        let responsible = card.attach_turn_id.as_deref() == Some(turn.turn_id.as_str());
        let outcome = if let Some(ack_id) = card.attach_acknowledgement_id.as_deref() {
            let ack = db
                .collection::<AssistantAcknowledgement>(ACKS)
                .find_one(doc! {"_id": ack_id, "user_id": &row.user_id})
                .session(&mut *session)
                .await?;
            match decision(ack.as_ref(), now) {
                CardDecision::Pending => None,
                CardDecision::Denied => Some(CardOutcome::AttachDeclined),
                CardDecision::Expired => Some(CardOutcome::AttachExpired),
                // A turn admitted after the owner allowed the attachment ended
                // without attaching it.
                CardDecision::Allowed { decided_at, .. }
                    if responsible || decided_at.is_some_and(|at| at < turn.started_at) =>
                {
                    Some(failure(error).unwrap_or(CardOutcome::AttachNotStarted))
                }
                CardDecision::Allowed { .. } => None,
            }
        } else if responsible {
            Some(failure(error).unwrap_or(match card.attach_attempt {
                AttachAttempt::Failed => CardOutcome::AttachFailed,
                AttachAttempt::Mismatch => CardOutcome::AttachSelectionMismatch,
                AttachAttempt::None => CardOutcome::AttachNotStarted,
            }))
        } else {
            None
        };
        if let Some(outcome) = outcome {
            cards::exit_in_session(db, session, &card, outcome).await?;
        }
    }
    Ok(())
}

fn failure(error: Option<&str>) -> Option<CardOutcome> {
    match error? {
        "turn_lost" => Some(CardOutcome::TurnLost),
        _ => Some(CardOutcome::TurnFailed),
    }
}

async fn exit(db: &Database, card: &AssistantSkillCard, outcome: CardOutcome) -> AppResult<()> {
    let mut session = db.client().start_session().await?;
    let db_tx = db.clone();
    let card_tx = card.clone();
    session
        .start_transaction()
        .and_run2(async move |session| {
            let operation: AppResult<()> = Box::pin(async {
                if cards::exit_in_session(&db_tx, session, &card_tx, outcome).await?
                    && let Some(event) = card_tx.action_event_id.as_deref()
                {
                    db_tx
                        .collection::<Document>(CONVERSATIONS)
                        .update_one(
                            doc! {"_id": &card_tx.conversation_id, "user_id": &card_tx.user_id},
                            doc! {"$pull": {"pending_events": {"id": event}}},
                        )
                        .session(&mut *session)
                        .await?;
                }
                Ok(())
            })
            .await;
            super::super::api_key_mutation_service::transaction_result(operation)
        })
        .await
        .map_err(super::super::api_key_mutation_service::map_transaction_error)
}

/// One keyset walk of the sweep. Each walk visits every matching record over
/// successive ticks, so no record waits behind others beyond the batch limit.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Walk {
    InFlight,
    RunMarkers,
    CardMarkers,
}

/// Per-database scan positions (the last `conversation_id` visited). Progress
/// only, never a fact: every pass recomputes its result from MongoDB, so a
/// lost position (a restart) only restarts the walk.
static POSITIONS: LazyLock<Mutex<HashMap<(String, Walk), String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn position(db: &Database, walk: Walk) -> Option<String> {
    POSITIONS
        .lock()
        .ok()?
        .get(&(db.name().to_owned(), walk))
        .cloned()
}

/// Continue after the batch's last conversation when it was full, otherwise
/// start over on the next tick.
fn advance(db: &Database, walk: Walk, last: Option<&str>, full: bool) {
    if let Ok(mut positions) = POSITIONS.lock() {
        let key = (db.name().to_owned(), walk);
        match last.filter(|_| full) {
            Some(last) => {
                positions.insert(key, last.to_owned());
            }
            None => {
                positions.remove(&key);
            }
        }
    }
}

fn after(db: &Database, walk: Walk, mut filter: Document) -> Document {
    if let Some(after) = position(db, walk) {
        filter.insert("conversation_id", doc! {"$gt": after});
    }
    filter
}

/// Backstops for in-flight cards and the thread markers, from the existing
/// assistant sweep. Each tick reads one batch per walk through the new
/// collections' indexes and writes only where a record needs a change.
pub async fn sweep(db: &Database) -> AppResult<()> {
    sweep_batch(db, SWEEP_LIMIT).await
}

pub(crate) async fn sweep_batch(db: &Database, limit: i64) -> AppResult<()> {
    in_flight(db, limit).await?;
    restore_run_markers(db, limit).await?;
    restore_card_markers(db, limit).await
}

/// In-flight cards (one per thread, walked by `conversation_id` on the
/// active-card index). A card whose owner-action event is no longer queued
/// and whose responsible turn is not live has a definitive state: its move
/// and its event committed together, and admission moves it in the
/// transaction that drains the event. It ends at once.
async fn in_flight(db: &Database, limit: i64) -> AppResult<()> {
    let now = Utc::now();
    let active: Vec<AssistantSkillCard> = db
        .collection::<AssistantSkillCard>(CARDS)
        .find(after(db, Walk::InFlight, doc! {"active": true}))
        .sort(doc! {"conversation_id": 1})
        .limit(limit)
        .await?
        .try_collect()
        .await?;
    advance(
        db,
        Walk::InFlight,
        active.last().map(|card| card.conversation_id.as_str()),
        active.len() as i64 == limit,
    );
    for card in active {
        // A card waiting on the owner's decision costs nothing until its
        // check is due (the owner card's expiry).
        if card.attach_acknowledgement_id.is_some()
            && card.attach_check_at.is_some_and(|at| at > now)
        {
            continue;
        }
        let agent = db
            .collection::<AssistantAgent>(AGENTS)
            .find_one(doc! {"_id": &card.agent_id})
            .await?;
        if agent.is_none_or(|agent| agent.destroyed_at.is_some()) {
            exit(db, &card, CardOutcome::AgentUnavailable).await?;
            continue;
        }
        if let Some(ack_id) = card.attach_acknowledgement_id.as_deref() {
            let ack = db
                .collection::<AssistantAcknowledgement>(ACKS)
                .find_one(doc! {"_id": ack_id, "user_id": &card.user_id})
                .await?;
            match decision(ack.as_ref(), now) {
                CardDecision::Denied => exit(db, &card, CardOutcome::AttachDeclined).await?,
                CardDecision::Expired => exit(db, &card, CardOutcome::AttachExpired).await?,
                CardDecision::Allowed { expires_at, .. } if expires_at <= now => {
                    exit(db, &card, CardOutcome::AttachNotStarted).await?
                }
                CardDecision::Allowed { expires_at, .. } => {
                    cards::transition(
                        db,
                        None,
                        &card,
                        doc! {"attach_check_at": bson::DateTime::from_chrono(expires_at)},
                    )
                    .await?;
                }
                CardDecision::Pending => {
                    let at = ack.map_or(now, |ack| ack.expires_at);
                    cards::transition(
                        db,
                        None,
                        &card,
                        doc! {"attach_check_at": bson::DateTime::from_chrono(at)},
                    )
                    .await?;
                }
            }
            continue;
        }
        let row = db
            .collection::<AssistantConversation>(CONVERSATIONS)
            .find_one(doc! {"_id": &card.conversation_id, "user_id": &card.user_id})
            .await?;
        let Some(row) = row else {
            continue;
        };
        let queued = card
            .action_event_id
            .as_deref()
            .is_some_and(|id| events::queued_ids(&row).contains(&id));
        let responsible_live = card.attach_turn_id.as_deref().is_some_and(|turn| {
            super::super::assistant_nyxagent::live_turn(&row, now)
                .is_some_and(|live| live.turn_id == turn)
        });
        if queued || responsible_live {
            continue;
        }
        // The revision fence in `exit` makes a stale read harmless: a card
        // that admission moved after this read is left alone.
        exit(
            db,
            &card,
            if card.status == CardStatus::Starting || card.attach_turn_id.is_none() {
                CardOutcome::StartLost
            } else {
                CardOutcome::AttachNotStarted
            },
        )
        .await?;
    }
    Ok(())
}

/// Old replicas rewrite conversations without the skill markers; restore them
/// from the records. One batch of open runs (walked by `conversation_id` on
/// the open-run index) is compared with its conversations in one read, and
/// only a mismatch is written.
async fn restore_run_markers(db: &Database, limit: i64) -> AppResult<()> {
    let open: Vec<Document> = db
        .collection::<Document>(RUNS)
        .find(after(db, Walk::RunMarkers, doc! {"open": true}))
        .sort(doc! {"conversation_id": 1})
        .limit(limit)
        .projection(doc! {"_id": 1, "user_id": 1, "conversation_id": 1})
        .await?
        .try_collect()
        .await?;
    advance(
        db,
        Walk::RunMarkers,
        open.last()
            .and_then(|run| run.get_str("conversation_id").ok()),
        open.len() as i64 == limit,
    );
    if open.is_empty() {
        return Ok(());
    }
    let ids: Vec<&str> = open
        .iter()
        .filter_map(|run| run.get_str("conversation_id").ok())
        .collect();
    let rows: Vec<Document> = db
        .collection::<Document>(CONVERSATIONS)
        .find(doc! {"_id": {"$in": ids.clone()}})
        .projection(doc! {"user_id": 1, "skill_activity": 1, "open_skill_run_id": 1})
        .await?
        .try_collect()
        .await?;
    for run in &open {
        let (Ok(id), Ok(owner), Ok(conversation)) = (
            run.get_str("_id"),
            run.get_str("user_id"),
            run.get_str("conversation_id"),
        ) else {
            continue;
        };
        let marked = rows
            .iter()
            .find(|row| row.get_str("_id").ok() == Some(conversation));
        let Some(row) = marked.filter(|row| row.get_str("user_id").ok() == Some(owner)) else {
            continue;
        };
        if row.get_bool("skill_activity").ok() == Some(true)
            && row.get_str("open_skill_run_id").ok() == Some(id)
        {
            continue;
        }
        db.collection::<Document>(CONVERSATIONS)
            .update_one(
                doc! {"_id": conversation, "user_id": owner, "$or": [
                    {"open_skill_run_id": {"$ne": id}}, {"skill_activity": {"$ne": true}},
                ]},
                doc! {"$set": {"open_skill_run_id": id, "skill_activity": true}},
            )
            .await?;
    }
    Ok(())
}

/// Every thread with cards keeps `skill_activity`, so history and the hooks
/// find them. One batch of distinct threads with cards (grouped by
/// `conversation_id` on the conversation/status index, so a tick covers
/// `limit` threads however many cards each holds) is compared with its
/// conversations in one read; only unmarked conversations are written.
async fn restore_card_markers(db: &Database, limit: i64) -> AppResult<()> {
    let batch: Vec<Document> = db
        .collection::<Document>(CARDS)
        .aggregate(vec![
            doc! {"$match": after(db, Walk::CardMarkers, doc! {})},
            doc! {"$sort": {"conversation_id": 1}},
            doc! {"$group": {"_id": "$conversation_id"}},
            doc! {"$sort": {"_id": 1}},
            doc! {"$limit": limit},
        ])
        .await?
        .try_collect()
        .await?;
    let ids: Vec<&str> = batch
        .iter()
        .filter_map(|thread| thread.get_str("_id").ok())
        .collect();
    advance(
        db,
        Walk::CardMarkers,
        ids.last().copied(),
        ids.len() as i64 == limit,
    );
    if ids.is_empty() {
        return Ok(());
    }
    let rows: Vec<Document> = db
        .collection::<Document>(CONVERSATIONS)
        .find(doc! {"_id": {"$in": ids.clone()}})
        .projection(doc! {"skill_activity": 1})
        .await?
        .try_collect()
        .await?;
    let unmarked: Vec<&str> = rows
        .iter()
        .filter(|row| row.get_bool("skill_activity").ok() != Some(true))
        .filter_map(|row| row.get_str("_id").ok())
        .collect();
    if !unmarked.is_empty() {
        db.collection::<Document>(CONVERSATIONS)
            .update_many(
                doc! {"_id": {"$in": unmarked}, "skill_activity": {"$ne": true}},
                doc! {"$set": {"skill_activity": true}},
            )
            .await?;
    }
    Ok(())
}
