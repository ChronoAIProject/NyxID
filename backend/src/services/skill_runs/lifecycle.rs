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

use serde_json::Value;

use super::{cards, events, runs, steps, waits};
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
        assistant_skill_run::{AssistantSkillRun, COLLECTION_NAME as RUNS},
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
/// so queued events dropped here are dropped with the commit. Returns the
/// run's audit records, written by the caller after the commit.
pub(crate) async fn settle_in_session(
    db: &Database,
    session: &mut ClientSession,
    row: &mut AssistantConversation,
    turn: &ActiveTurn,
    error: Option<&str>,
) -> AppResult<Vec<(&'static str, Value)>> {
    let mut audits = Vec::new();
    if row.skill_activity {
        settle_cards_in_session(db, session, row, turn, error).await?;
    }
    if row.open_skill_run_id.is_some() {
        settle_run_in_session(db, session, row, turn, error, &mut audits).await?;
    }
    Ok(audits)
}

/// The thread's open run when a turn ends. Only the turn the run is bound to
/// changes its steps: Stop cancels it, a failed or lost turn fails the
/// running step, a normal end pauses it (waits keep waiting; a proxy approval
/// still pending expires). Stop also drops the run's queued Resume or Retry.
async fn settle_run_in_session(
    db: &Database,
    session: &mut ClientSession,
    row: &mut AssistantConversation,
    turn: &ActiveTurn,
    error: Option<&str>,
    audits: &mut Vec<(&'static str, Value)>,
) -> AppResult<()> {
    let Some(run_id) = row.open_skill_run_id.clone() else {
        return Ok(());
    };
    let run = db
        .collection::<AssistantSkillRun>(RUNS)
        .find_one(doc! {"_id": &run_id, "user_id": &row.user_id, "conversation_id": &row.id})
        .session(&mut *session)
        .await?;
    let Some(run) = run.filter(|run| run.open) else {
        row.open_skill_run_id = None;
        return Ok(());
    };
    #[cfg(test)]
    crate::services::durable_wake_tests::after("skill_run_settle_read").await;
    let now = Utc::now();
    let stopped = error == Some("cancelled");
    let bound = run.turn_id.as_deref() == Some(turn.turn_id.as_str());
    let mut next = run.clone();
    let mut visible = false;
    if stopped && events::drop_for_run(&mut row.pending_events, &run.id) {
        next.resume_pending = None;
        visible = true;
    }
    if stopped && next.resume_pending.take().is_some() {
        visible = true;
    }
    if bound {
        visible |= steps::fold_pending(&mut next);
        if stopped {
            steps::cancel(&mut next, now, steps::code::STOPPED);
            // Nothing resumes by itself: the run's connect-link continuation
            // retires with it, and `row` (written with this commit) drops
            // any wake already queued for it.
            let retired = runs::retire_link_watches(db, &mut *session, &run).await?;
            row.pending_events.retain(|event| !retired.wakes(event));
        } else {
            waits::reconcile(
                db,
                Some(&mut *session),
                &mut next,
                now,
                waits::Mode::TurnEnd,
            )
            .await?;
            steps::turn_ended(&mut next, error, now);
        }
        next.turn_id = None;
        visible |= next.steps != run.steps || next.state != run.state;
    }
    if visible {
        steps::bump(&mut next, now);
        steps::store(db, Some(&mut *session), &run, &mut next, doc! {}).await?;
        audits.extend(steps::audits(&run, &next));
    } else if bound {
        db.collection::<Document>(RUNS)
            .update_one(
                {
                    let mut filter = doc! {"_id": &run.id, "user_id": &run.user_id, "revision": run.revision, "turn_id": &turn.turn_id, "open": true};
                    steps::match_version(&mut filter, run.version);
                    filter
                },
                doc! {"$set": {"turn_id": bson::Bson::Null}, "$inc": {"version": 1_i64}},
            )
            .session(&mut *session)
            .await?;
    }
    if !next.open {
        row.open_skill_run_id = None;
    }
    Ok(())
}

/// Destroying an agent (its threads become read-only) cancels its open runs
/// and clears their markers, in the destroy transaction: no run stays open
/// on a thread that can never run again. Returns the audit records.
pub(crate) async fn agent_destroyed_in_session(
    db: &Database,
    session: &mut ClientSession,
    agent_id: &str,
) -> AppResult<Vec<(&'static str, Value)>> {
    let open: Vec<AssistantSkillRun> = db
        .collection::<AssistantSkillRun>(RUNS)
        .find(doc! {"agent_id": agent_id, "open": true})
        .session(&mut *session)
        .await?
        .stream(&mut *session)
        .try_collect()
        .await?;
    let now = Utc::now();
    let mut audits = Vec::new();
    for run in open {
        let mut next = run.clone();
        steps::fold_pending(&mut next);
        steps::cancel(&mut next, now, steps::code::AGENT_UNAVAILABLE);
        runs::retire_link_continuations(db, &mut *session, &run).await?;
        next.turn_id = None;
        steps::bump(&mut next, now);
        if steps::store(db, Some(&mut *session), &run, &mut next, doc! {}).await? {
            steps::clear_marker(db, Some(&mut *session), &next).await?;
            audits.extend(steps::audits(&run, &next));
        }
    }
    Ok(audits)
}

/// Cards in flight when a turn ends (A1).
async fn settle_cards_in_session(
    db: &Database,
    session: &mut ClientSession,
    row: &mut AssistantConversation,
    turn: &ActiveTurn,
    error: Option<&str>,
) -> AppResult<()> {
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

/// The marker walks repair a state only an old binary can create, so they
/// run on every `MARKER_EVERY`th tick (the first tick included).
pub(crate) const MARKER_EVERY: u64 = 20;

/// Per-database sweep tick counters (progress only, like the positions).
static TICKS: LazyLock<Mutex<HashMap<String, u64>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn tick(db: &Database) -> u64 {
    TICKS.lock().map_or(0, |mut ticks| {
        let counter = ticks.entry(db.name().to_owned()).or_insert(0);
        let current = *counter;
        *counter = counter.wrapping_add(1);
        current
    })
}

/// Backstops from the existing assistant sweep. Every tick: in-flight cards,
/// run waits due for a recheck, and held details whose window ended. Every
/// `MARKER_EVERY`th tick: the marker walks. Each walk reads one bounded batch
/// through the new collections' indexes and writes only where a record needs
/// a change.
pub async fn sweep(db: &Database) -> AppResult<()> {
    let markers = tick(db).is_multiple_of(MARKER_EVERY);
    every_tick(db, SWEEP_LIMIT).await?;
    if markers {
        sweep_markers(db, SWEEP_LIMIT).await?;
    }
    Ok(())
}

async fn every_tick(db: &Database, limit: i64) -> AppResult<()> {
    in_flight(db, limit).await?;
    run_waits(db, limit).await?;
    steps::flush_due(db, limit).await
}

/// Both marker walks (one batch each).
pub(crate) async fn sweep_markers(db: &Database, limit: i64) -> AppResult<()> {
    restore_run_markers(db, limit).await?;
    restore_card_markers(db, limit).await
}

/// Every walk at once (tests use a small `limit`).
#[cfg(test)]
pub(crate) async fn sweep_batch(db: &Database, limit: i64) -> AppResult<()> {
    every_tick(db, limit).await?;
    sweep_markers(db, limit).await
}

/// Runs whose server waits are due for a recheck (an expiry, or a
/// connect link's status): what the server sees is applied without waking
/// anything. A recheck that changes nothing only moves `wait_check_at`.
async fn run_waits(db: &Database, limit: i64) -> AppResult<()> {
    run_waits_at(db, limit, Utc::now()).await
}

pub(crate) async fn run_waits_at(db: &Database, limit: i64, now: DateTime<Utc>) -> AppResult<()> {
    let due: Vec<AssistantSkillRun> = db
        .collection::<AssistantSkillRun>(RUNS)
        .find(doc! {"wait_check_at": {"$lte": bson::DateTime::from_chrono(now)}})
        .sort(doc! {"wait_check_at": 1})
        .limit(limit)
        .await?
        .try_collect()
        .await?;
    for run in due {
        #[cfg(test)]
        crate::services::durable_wake_tests::after("skill_run_wait_read").await;
        let mut next = run.clone();
        if waits::reconcile(db, None, &mut next, now, waits::Mode::Background).await? {
            steps::bump(&mut next, now);
            if !next.open {
                steps::fold_pending(&mut next);
            }
            if steps::store_ending(db, &run, &mut next, doc! {}).await? {
                steps::emit(db, &run.user_id, None, &steps::audits(&run, &next)).await;
            }
        } else {
            steps::derive(&mut next, now);
            let mut filter = doc! {"_id": &run.id, "revision": run.revision};
            steps::match_version(&mut filter, run.version);
            db.collection::<Document>(RUNS)
                .update_one(
                    filter,
                    doc! {"$set": {"wait_check_at": next
                    .wait_check_at
                    .map_or(bson::Bson::Null, |at| bson::DateTime::from_chrono(at).into())}, "$inc": {"version": 1_i64}},
                )
                .await?;
        }
    }
    Ok(())
}

/// A run left bound to a turn that no longer exists (an old binary settled
/// it without the hook) ends that turn as lost, so nothing stays running.
pub(crate) async fn settle_lost(
    db: &Database,
    owner: &str,
    run_id: &str,
    turn: &str,
) -> AppResult<()> {
    let Some(run) = db
        .collection::<AssistantSkillRun>(RUNS)
        .find_one(doc! {"_id": run_id, "user_id": owner, "turn_id": turn, "open": true})
        .await?
    else {
        return Ok(());
    };
    #[cfg(test)]
    crate::services::durable_wake_tests::after("skill_run_lost_read").await;
    let now = Utc::now();
    let mut next = run.clone();
    steps::fold_pending(&mut next);
    waits::reconcile(db, None, &mut next, now, waits::Mode::TurnEnd).await?;
    steps::turn_ended(&mut next, Some("turn_lost"), now);
    next.turn_id = None;
    steps::bump(&mut next, now);
    if steps::store_ending(db, &run, &mut next, doc! {"turn_id": turn, "open": true}).await? {
        steps::emit(db, owner, None, &steps::audits(&run, &next)).await;
    }
    Ok(())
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
/// the open-run index) is compared with its conversations in one read; only
/// a mismatch is repaired, by [`restore_run_marker`].
async fn restore_run_markers(db: &Database, limit: i64) -> AppResult<()> {
    let open: Vec<Document> = db
        .collection::<Document>(RUNS)
        .find(after(db, Walk::RunMarkers, doc! {"open": true}))
        .sort(doc! {"conversation_id": 1})
        .limit(limit)
        .projection(doc! {"_id": 1, "user_id": 1, "conversation_id": 1, "turn_id": 1})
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
        .projection(
            doc! {"user_id": 1, "skill_activity": 1, "open_skill_run_id": 1,
            "active_turn.turn_id": 1},
        )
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
        let live = row
            .get_document("active_turn")
            .ok()
            .and_then(|turn| turn.get_str("turn_id").ok());
        if let Ok(bound) = run.get_str("turn_id")
            && live != Some(bound)
        {
            settle_lost(db, owner, id, bound).await?;
            continue;
        }
        if row.get_bool("skill_activity").ok() == Some(true)
            && row.get_str("open_skill_run_id").ok() == Some(id)
        {
            continue;
        }
        restore_run_marker(db, owner, conversation, id).await?;
    }
    Ok(())
}

/// Repair one thread's marker for `run_id` in a transaction that re-reads
/// the run and the conversation: the marker is set only while that run is
/// still open and the conversation names no other open run, so a valid
/// marker is never replaced. A real run write fences terminal transitions,
/// including when their marker clear matches nothing. A run started after
/// the reads writes the same conversation, so repair retries against it.
pub(crate) async fn restore_run_marker(
    db: &Database,
    owner: &str,
    conversation: &str,
    run_id: &str,
) -> AppResult<()> {
    let context = (
        db.clone(),
        owner.to_owned(),
        conversation.to_owned(),
        run_id.to_owned(),
    );
    #[cfg(test)]
    let mut first = true;
    crate::services::transaction_service::run_db_only(
        db,
        &context,
        move |session, (db, owner, conversation, run_id)| {
            #[cfg(test)]
            let pause = std::mem::replace(&mut first, false);
            Box::pin(async move {
                let open = |id: &str| {
                    doc! {"_id": id, "user_id": owner, "conversation_id": conversation,
                    "open": true}
                };
                let runs = db.collection::<Document>(RUNS);
                if runs
                    .find_one(open(run_id))
                    .projection(doc! {"_id": 1})
                    .session(&mut *session)
                    .await?
                    .is_none()
                {
                    return Ok(());
                }
                let Some(row) = db
                    .collection::<Document>(CONVERSATIONS)
                    .find_one(doc! {"_id": conversation, "user_id": owner})
                    .projection(doc! {"skill_activity": 1, "open_skill_run_id": 1})
                    .session(&mut *session)
                    .await?
                else {
                    return Ok(());
                };
                let named = row.get_str("open_skill_run_id").ok();
                if named == Some(run_id.as_str()) && row.get_bool("skill_activity").ok() == Some(true)
                {
                    return Ok(());
                }
                if let Some(other) = named.filter(|other| *other != run_id.as_str())
                    && runs
                        .find_one(open(other))
                        .projection(doc! {"_id": 1})
                        .session(&mut *session)
                        .await?
                        .is_some()
                {
                    return Ok(());
                }
                #[cfg(test)]
                if pause {
                    crate::services::durable_wake_tests::after("skill_run_marker_read").await;
                }
                if runs.update_one(open(run_id), doc! {"$inc": {"version": 1_i64}})
                    .session(&mut *session).await?.matched_count != 1 {
                    return Ok(());
                }
                db.collection::<Document>(CONVERSATIONS)
                    .update_one(
                        doc! {"_id": conversation, "user_id": owner},
                        doc! {"$set": {"open_skill_run_id": run_id.as_str(), "skill_activity": true}},
                    )
                    .session(&mut *session)
                    .await?;
                Ok(())
            })
        },
    )
    .await
}

/// The next `limit` distinct card-holding threads after `after`, ascending.
/// `$sort` then `$group` on the `{conversation_id, status}` index is a
/// streaming distinct scan, and the final `$limit` stops it: the keys
/// examined stay within a small multiple of `limit`, however many threads
/// hold cards (asserted with `explain` in the tests). No `$sort` may follow
/// the `$group`: that would make the scan read every remaining thread.
pub(crate) fn card_marker_pipeline(after: Option<&str>, limit: i64) -> Vec<Document> {
    let filter = after.map_or_else(
        Document::new,
        |after| doc! {"conversation_id": {"$gt": after}},
    );
    vec![
        doc! {"$match": filter},
        doc! {"$sort": {"conversation_id": 1}},
        doc! {"$group": {"_id": "$conversation_id"}},
        doc! {"$limit": limit},
    ]
}

/// Every thread with cards keeps `skill_activity`, so history and the hooks
/// find them. One batch of distinct threads with cards (grouped by
/// `conversation_id` on the conversation/status index, so a tick covers
/// `limit` threads however many cards each holds) is compared with its
/// conversations in one read; only unmarked conversations are written.
async fn restore_card_markers(db: &Database, limit: i64) -> AppResult<()> {
    let batch: Vec<Document> = db
        .collection::<Document>(CARDS)
        .aggregate(card_marker_pipeline(
            position(db, Walk::CardMarkers).as_deref(),
            limit,
        ))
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
