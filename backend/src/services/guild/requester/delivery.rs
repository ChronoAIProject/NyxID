use super::*;
use crate::models::{assistant_conversation::AgentEvent, assistant_message};
use crate::services::assistant_steering;
use access::Access;

#[derive(Clone)]
pub(crate) struct Admission {
    pub(crate) input: Input,
    pub(crate) epoch: i64,
    // Display only. The queued event remains a reference and the model gets separate input.
    pub(crate) notice: render::Notice,
}

fn input(row: &Link, d: &Delivery) -> Input {
    Input {
        source_id: row.id.clone(),
        receipt_id: d.receipt.clone(),
        event_id: d.event.clone(),
        work_item_id: d.item.clone(),
        creator: Some(Creator {
            creator_ref: row.creator_ref.clone(),
            conversation_id: row.conversation_id.clone(),
            turn_id: row.turn_id.clone(),
        }),
    }
}

fn verify(row: &Link, i: &Input) -> AppResult<()> {
    if row.id != i.source_id
        || (row.communication.is_none() && row.item.as_ref() != Some(&i.work_item_id))
        || row.phase != "linked"
        || !i.creator.as_ref().is_some_and(|c| {
            c.creator_ref == row.creator_ref
                && c.conversation_id == row.conversation_id
                && c.turn_id == row.turn_id
        })
        || !row
            .pending
            .first()
            .into_iter()
            .chain(row.in_flight.as_ref())
            .any(|d| d.receipt == i.receipt_id && d.event == i.event_id && d.item == i.work_item_id)
    {
        return Err(invalid());
    }
    Ok(())
}

async fn at_limit(db: &Database, thread: &AssistantConversation) -> AppResult<bool> {
    if live(db).await? {
        Ok(thread
            .guild_continuation
            .as_ref()
            .is_some_and(|c| c.starts >= limits::CHAT_CONTINUATIONS))
    } else {
        Ok(thread.event_streak >= team::MAX_EVENT_STREAK)
    }
}

fn history(thread: &mut AssistantConversation, i: &Input, started: bool) {
    let starts = thread.guild_continuation.as_ref().map_or(0, |c| c.starts);
    thread.guild_continuation = Some(Box::new(Continuation {
        receipt_id: i.receipt_id.clone(),
        work_item_id: i.work_item_id.clone(),
        starts: starts.saturating_add(i32::from(started)),
    }));
}

fn queue_id(receipt: &str) -> String {
    format!("workspace-{receipt}")
}

async fn queue(db: &Database, row: &Link, d: &Delivery) -> AppResult<()> {
    transaction_service::run_db_only(db, &(db, row, d), |tx, (db, row, d)| {
        Box::pin(async move {
            let thread = db
                .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
                .find_one(doc! {"_id":&row.conversation_id,"user_id":&row.user_id})
                .session(&mut *tx)
                .await?
                .ok_or_else(invalid)?;
            access::fence(db, tx, row, &thread).await?;
            let mut filter = owned(row);
            filter.extend(doc! {"pending.0.receipt":&d.receipt,"pending.0.turn":null});
            if links(db)
                .update_one(filter, doc! {"$set":{"pending.0.queued":true}})
                .session(&mut *tx)
                .await?
                .matched_count
                != 1
            {
                return Err(deferred());
            }
            let mut event = team::event("message", String::new(), None);
            event.id = queue_id(&d.receipt);
            event.guild_input = Some(Box::new(input(row, d)));
            if !chat::append_events_in_session(db, &row.user_id, &row.conversation_id, &[event], tx)
                .await?
            {
                return Err(invalid());
            }
            Ok(())
        })
    })
    .await
}

pub(crate) async fn admit(
    db: &Database,
    tx: &mut ClientSession,
    thread: &mut AssistantConversation,
    turn: &str,
    a: &Admission,
) -> AppResult<AgentEvent> {
    let row = links(db)
        .find_one(
            doc! {"_id":&a.input.source_id,"epoch":a.epoch,"parent":null,"pending.0.queued":true,
            "pending.0.turn":null,"$expr":{"$gt":["$lease_until","$$NOW"]}},
        )
        .session(&mut *tx)
        .await?
        .ok_or_else(invalid)?;
    verify(&row, &a.input)?;
    access::fence(db, tx, &row, thread).await?;
    let d = &row.pending[0];
    if !matches!(d.kind.as_str(), "terminal" | "wait" | "message")
        || stale(&row, d)
        || notice_only(&row, d)
    {
        return Err(invalid());
    }
    if at_limit(db, thread).await? {
        return Err(AppError::RateLimited);
    }
    let index = thread
        .pending_events
        .iter()
        .position(|e| e.id == queue_id(&d.receipt))
        .ok_or_else(invalid)?;
    let mut event = thread.pending_events.remove(index);
    verify(&row, event.guild_input.as_ref().ok_or_else(invalid)?)?;
    event.reply_to = row.destination.iter().map(|d| d.origin.clone()).collect();
    history(thread, &a.input, true);
    let mut admitted = d.clone();
    admitted.turn = Some(turn.to_owned());
    let mut guard = owned(&row);
    guard.extend(doc! {"in_flight":null,"pending.0.receipt":&d.receipt});
    let due = (row.pending.len() > 1).then(DateTime::now);
    let update = doc! {"$pop":{"pending":-1},"$set":{
    "in_flight":bson::to_bson(&admitted).map_err(|_|invalid())?,"lease_until":null,"due_at":due}};
    if links(db)
        .update_one(guard, update)
        .session(tx)
        .await?
        .matched_count
        != 1
    {
        return Err(deferred());
    }
    Ok(event)
}

fn notice_only(row: &Link, d: &Delivery) -> bool {
    // W19 allows only named outcomes to start a chat turn.
    d.status.as_deref() == Some("closed") || (d.kind == "wait" && row.waits >= limits::WAIT_STARTS)
}

fn part_question(row: &Link, d: &Delivery) -> bool {
    d.kind == "question" && d.ask.is_some() && row.item.as_ref() != Some(&d.item)
}

fn stale(row: &Link, d: &Delivery) -> bool {
    (row.communication.is_none() && d.item != row.item.as_deref().unwrap_or_default())
        || (d.kind == "wait" && row.pending.iter().any(|p| p.kind == "terminal"))
        || (d.kind != "terminal" && d.ask.is_none() && d.revision.is_some_and(|r| r < row.revision))
}

fn steering_target<'a>(row: &Link, thread: &'a AssistantConversation) -> Option<&'a str> {
    let turn = thread.active_turn.as_ref()?;
    // Another root may finish during this response. Let it start its own
    // report instead of giving the running turn two possible follow-up sources.
    if row.parent.is_none()
        && row.communication.is_none()
        && turn
            .events
            .iter()
            .filter_map(|e| e.guild_input.as_deref())
            .any(|i| i.source_id != row.id)
    {
        return None;
    }
    if turn.turn_id == row.turn_id
        || row
            .in_flight
            .as_ref()
            .is_some_and(|d| d.turn.as_ref() == Some(&turn.turn_id))
        || row.parent.as_ref().is_some_and(|p| {
            turn.guild
                .as_ref()
                .is_some_and(|m| m.run_id == p.run && m.round == p.round)
        })
    {
        return Some(&turn.turn_id);
    }
    None
}

pub(crate) async fn steering(
    db: &Database,
    tx: &mut ClientSession,
    thread: &mut AssistantConversation,
    i: &Input,
    epoch: i64,
) -> AppResult<()> {
    let row = links(db)
        .find_one(
            doc! {"_id":&i.source_id,"epoch":epoch,"pending.0.turn":null,"pending.0.queued":false,
            "$expr":{"$gt":["$lease_until","$$NOW"]}},
        )
        .session(&mut *tx)
        .await?
        .ok_or_else(invalid)?;
    verify(&row, i)?;
    let turn = thread.active_turn.as_ref().ok_or_else(invalid)?;
    if steering_target(&row, thread).is_none()
        || stale(&row, &row.pending[0])
        || notice_only(&row, &row.pending[0])
        || row.pending[0].receipt != i.receipt_id
    {
        return Err(invalid());
    }
    access::fence(db, tx, &row, thread).await?;
    if row.parent.is_some() {
        worker::check_turn(db, thread).await?
    }
    links(db)
        .update_one(
            owned(&row),
            doc! {"$set":{"pending.0.turn":&turn.turn_id,"pending.0.steering":true}},
        )
        .session(tx)
        .await?;
    if row.communication.is_none() {
        history(thread, i, false);
    }
    Ok(())
}

pub(crate) async fn check_turn(db: &Database, thread: &AssistantConversation) -> AppResult<()> {
    let turn = chat::live_turn(thread, Utc::now())
        .filter(|t| !t.stop_requested)
        .ok_or_else(invalid)?;
    for i in turn.events.iter().filter_map(|e| e.guild_input.as_deref()) {
        let row = links(db)
            .find_one(doc! {"_id":&i.source_id})
            .await?
            .ok_or_else(invalid)?;
        let active = row
            .pending
            .first()
            .into_iter()
            .chain(row.in_flight.as_ref())
            .any(|p| p.turn.as_ref() == Some(&turn.turn_id) && p.receipt == i.receipt_id);
        if active {
            verify(&row, i)?
        } else if steering_target(&row, thread).is_none() || !row.consumed.contains(&i.receipt_id) {
            return Err(invalid());
        }
        access::local(db, &row, thread).await?;
    }
    Ok(())
}

pub(crate) async fn before_publish(
    state: &AppState,
    thread: &AssistantConversation,
) -> AppResult<()> {
    let i = thread
        .active_turn
        .as_ref()
        .and_then(|t| t.events.first())
        .and_then(|e| e.guild_input.as_ref())
        .ok_or_else(invalid)?;
    let row = links(&state.db)
        .find_one(doc! {"_id":&i.source_id})
        .await?
        .ok_or_else(invalid)?;
    verify(&row, i)?;
    if row.in_flight.as_ref().and_then(|d| d.turn.as_ref())
        != thread.active_turn.as_ref().map(|t| &t.turn_id)
    {
        return Err(invalid());
    }
    access::local(&state.db, &row, thread).await?;
    Access::load(state, &row).await?.read(&row).await?;
    Ok(())
}

/// Release one reservation in the transaction that commits the answer.
/// A wait and its eventual terminal event never share a reservation.
async fn complete(
    db: &Database,
    tx: &mut ClientSession,
    row: &Link,
    d: &Delivery,
    taken: bool,
    revisions: bool,
) -> AppResult<()> {
    let admitted = d.turn.is_some() && !d.steering;
    let mut set = doc! {"due_at":DateTime::now()};
    if admitted {
        set.insert("in_flight", bson::Bson::Null);
    } else {
        set.insert("lease_until", bson::Bson::Null);
    }
    if d.kind == "terminal" {
        set.insert("terminal", true);
        if d.steering && revisions {
            // A definite refusal clears steering before we get here. An
            // uncertain dispatch must not be offered to another turn either.
            set.insert("presented_revision", d.revision.ok_or_else(invalid)?);
        }
    }
    let mut update = doc! {"$set":set,"$inc":{"waits":i32::from(d.kind=="wait" && !notice_only(row,d) && (admitted || d.steering || taken))}};
    if !admitted {
        update.insert("$pop", doc! {"pending":-1});
    }
    // Revisions cover status updates. Keep the bounded directed-message IDs
    // through closure so a newer event ID cannot re-present the same message.
    let mut add = Document::new();
    if d.kind != "update" || d.steering {
        add.insert("consumed", &d.receipt);
    }
    if let Some(revision) = d.revision
        && d.ask.is_none()
    {
        update.insert("$max", doc! {"revision":revision});
    }
    if taken && let Some(id) = &d.guidance {
        add.insert("ack", id);
    }
    if !add.is_empty() {
        update.insert("$addToSet", add);
    }
    let filter = if admitted {
        doc! {"_id":&row.id,"phase":"linked","in_flight.receipt":&d.receipt,"in_flight.turn":&d.turn}
    } else {
        let mut filter = owned(row);
        filter.extend(doc! {"pending.0.receipt":&d.receipt,"pending.0.turn":&d.turn});
        filter
    };
    if links(db)
        .update_one(filter, update)
        .session(&mut *tx)
        .await?
        .matched_count
        != 1
    {
        return Err(deferred());
    }
    if d.queued && d.turn.is_none() {
        db.collection::<Document>(assistant_conversation::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&row.conversation_id,"user_id":&row.user_id},
                doc! {"$pull":{"pending_events":{"id":queue_id(&d.receipt)}}},
            )
            .session(tx)
            .await?;
    }
    Ok(())
}

pub(crate) async fn settled(
    db: &Database,
    tx: &mut ClientSession,
    thread: &AssistantConversation,
    success: bool,
) -> AppResult<bool> {
    let turn = thread.active_turn.as_ref().ok_or_else(invalid)?;
    let i = turn
        .events
        .first()
        .and_then(|e| e.guild_input.as_deref())
        .ok_or_else(invalid)?;
    let Some(row) = links(db)
        .find_one(doc! {"_id":&i.source_id,"in_flight.turn":&turn.turn_id})
        .session(&mut *tx)
        .await?
    else {
        return Ok(false);
    };
    verify(&row, i)?;
    if turn.stop_requested {
        store::end_in_session(db, tx, &row, "stopped").await?;
        return Ok(false);
    }
    let allowed = match access::fence(db, tx, &row, thread).await {
        Ok(()) => true,
        Err(
            AppError::AssistantTurnRequired
            | AppError::NotFound(_)
            | AppError::SecurityReadinessUnavailable,
        ) => false,
        Err(e) => return Err(e),
    };
    complete(
        db,
        tx,
        &row,
        row.in_flight.as_ref().ok_or_else(invalid)?,
        allowed && success,
        false,
    )
    .await?;
    Ok(allowed)
}

async fn finish(
    db: &Database,
    row: &Link,
    d: &Delivery,
    taken: bool,
    revisions: bool,
) -> AppResult<()> {
    transaction_service::run_db_only(
        db,
        &(db, row, d, taken, revisions),
        |tx, (db, row, d, taken, revisions)| Box::pin(complete(db, tx, row, d, *taken, *revisions)),
    )
    .await
}

use crate::{models::workspace_proposal, services::assistant_workspaces::setup::answer};

async fn notice(
    db: &Database,
    row: &Link,
    d: &Delivery,
    text: &render::Notice,
    offer: Option<&workspace_proposal::Proposal>,
) -> AppResult<()> {
    transaction_service::run_db_only(
        db,
        &(db, row, d, text, offer),
        |tx, (db, row, d, text, offer)| Box::pin(write_notice(db, tx, row, d, text, *offer)),
    )
    .await
}

async fn write_notice(
    db: &Database,
    tx: &mut ClientSession,
    row: &Link,
    d: &Delivery,
    text: &render::Notice,
    offer: Option<&workspace_proposal::Proposal>,
) -> AppResult<()> {
    if let Some(p) = offer {
        erasure_admission::fence_in_session(db, &row.user_id, tx).await?;
        db.collection::<workspace_proposal::Proposal>(workspace_proposal::COLLECTION_NAME)
            .insert_one(p)
            .session(&mut *tx)
            .await?;
    }
    let idle = !(part_question(row, d) || d.kind == "question" && row.parent.is_none());
    append_notice(db, tx, row, &text.text, idle, text.metadata()).await?;
    complete(db, tx, row, d, true, false).await
}

pub(super) async fn append_notice(
    db: &Database,
    tx: &mut ClientSession,
    row: &Link,
    text: &str,
    idle: bool,
    metadata: Option<assistant_message::TurnMetadata>,
) -> AppResult<()> {
    let mut filter = doc! {"_id":&row.conversation_id,"user_id":&row.user_id};
    if idle {
        filter.insert("active_turn", bson::Bson::Null);
    }
    let thread = db
        .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
        .find_one_and_update(
            filter,
            doc! {"$inc":{"message_count":1_i64},"$currentDate":{"updated_at":true}},
        )
        .session(&mut *tx)
        .await?
        .ok_or_else(deferred)?;
    access::fence_for(db, tx, row, &thread, access::Usage::delivery(row)).await?;
    let mut message = doc! {
        "_id":Uuid::new_v4().to_string(),"user_id":&row.user_id,"conversation_id":&thread.id,
        "turn_id":&row.turn_id,"seq":thread.message_count+1,"role":"event","text":text,"status":"completed",
        "created_at":DateTime::now(),"origin":"event","activities":[],"attachments":[],"activity_total":0_i64
    };
    if let Some(meta) = metadata {
        message.insert(
            "turn_metadata",
            bson::to_bson(&meta).map_err(|_| invalid())?,
        );
    }
    db.collection::<Document>(assistant_message::COLLECTION_NAME)
        .insert_one(message)
        .session(&mut *tx)
        .await?;
    Ok(())
}

async fn resolve_steering(
    db: &Database,
    row: &Link,
    d: &Delivery,
    revisions: bool,
) -> AppResult<()> {
    let ledger = db
        .collection::<Document>(assistant_message::COLLECTION_NAME)
        .find_one(
            doc! {"conversation_id":&row.conversation_id,"user_id":&row.user_id,"turn_id":&d.turn,
            "steering.client_request_id":format!("guild-{}",d.receipt)},
        )
        .projection(doc! {"steering.outcome":1})
        .await?;
    let outcome = ledger
        .as_ref()
        .and_then(|r| r.get_document("steering").ok())
        .and_then(|s| s.get_str("outcome").ok());
    if outcome == Some("refused") {
        // A definite refusal may be presented once at the next boundary.
        let mut filter = owned(row);
        filter.insert("pending.0.receipt", &d.receipt);
        let mut fields = doc! {"lease_until":null,"due_at":DateTime::now()};
        if revisions {
            // If the queue changed during the ledger read, the new signal
            // leaves this same reservation due for another resolution.
            let receipts: Vec<_> = row.pending.iter().map(|p| &p.receipt).collect();
            filter.insert(
                "$and",
                vec![doc! {"$expr":{"$eq":["$pending.receipt",receipts]}}],
            );
            let mut pending = row.pending.clone();
            pending[0].turn = None;
            pending[0].steering = false;
            pending[0].boundary_only = true;
            revisions::prioritize(&mut pending);
            fields.insert("pending", bson::to_bson(&pending).map_err(|_| invalid())?);
        } else {
            fields.extend(doc! {"pending.0.boundary_only":true,"pending.0.turn":null,
            "pending.0.steering":false});
        }
        links(db)
            .update_one(
                filter,
                doc! {"$set":fields,"$addToSet":{"consumed":&d.receipt}},
            )
            .await?;
        return Ok(());
    }
    // Never turn an ambiguous send into another model dispatch.
    finish(db, row, d, outcome == Some("applied"), revisions).await
}

// An ask and the move to waiting can be delivered in either order.
// Expand the wait into the same per-ask receipts as the individual events.
// A replay cannot offer a second code or start a model for a coded question.
async fn waiting_questions(db: &Database, row: &Link, d: &Delivery, a: &Access) -> AppResult<bool> {
    let item = a.read(row).await?;
    let Some(WaitFor::Asks { ask_ids }) = &item.waiting_for else {
        return Ok(false);
    };
    if item.status != guild_client::contract::lifecycle::Status::Waiting
        || i64::try_from(item.revision.0).ok() != d.revision
        || ask_ids.is_empty()
        || ask_ids.len() > 20
    {
        return Ok(false);
    }
    let mut pending = row.pending[1..].to_vec();
    for id in ask_ids {
        let receipt = digest(&format!("{}:{}:{id}", row.id, d.item));
        if row.consumed.contains(&receipt) || pending.iter().any(|p| p.receipt == receipt) {
            continue;
        }
        // Waiting on an agent must not consume a future escalation to the owner.
        let ask = match a.client.get_ask(&a.workspace, id).await {
            Ok(ask) => ask,
            Err(e) if worker::denied(&e) => continue,
            Err(e) => return Err(a.error(e)),
        };
        if ask.id != *id
            || ask.work_item_id.as_ref() != Some(&item.id)
            || ask.to != Party::Member(item.originator.clone())
            || ask.state != guild_client::contract::ask::AskState::Open
            || !matches!(
                ask.body,
                guild_client::contract::ask::AskBody::Question { .. }
            )
        {
            continue;
        }
        pending.push(Delivery {
            receipt,
            ask: Some(id.to_string()),
            kind: "question".into(),
            revision: None,
            status: None,
            ..d.clone()
        });
    }
    if pending.len() > limits::MAX_PENDING {
        return Ok(false);
    }
    let mut filter = owned(row);
    filter.extend(doc! {"pending.0.receipt":&d.receipt,"signals":0_i64});
    let result = links(db)
        .update_one(
            filter,
            doc! {
                "$set":{"pending":bson::to_bson(&pending).map_err(|_|invalid())?},
                "$max":{"revision":d.revision},"$addToSet":{"consumed":&d.receipt}
            },
        )
        .await?;
    if result.matched_count != 1 {
        return Err(deferred());
    }
    Ok(true)
}

async fn notice_language(
    db: &Database,
    row: &Link,
    thread: &AssistantConversation,
) -> AppResult<crate::models::nyxbot_channel::NoticeLanguage> {
    if let Some(destination) = &row.destination {
        let origin = &destination.origin;
        return Ok(crate::services::channel_notices::chat_language(
            db,
            &origin.nyxbot_channel_id,
            &origin.partition,
        )
        .await?
        .unwrap_or_default());
    }
    Ok(thread.workspace_notice_language.unwrap_or_default())
}

pub(super) async fn process(
    state: &AppState,
    db: &Database,
    row: &Link,
    engine: &dyn worker::Engine,
    revisions: bool,
) -> AppResult<Option<Duration>> {
    let thread = access::thread(db, row).await?;
    access::local_for(db, row, &thread, access::Usage::delivery(row)).await?;
    if revisions && revisions::restore_order(db, row, true).await? {
        return Ok(None);
    }
    if let Some(id) = row.ack.first() {
        render::acknowledge(&Access::delivery(state, row, false).await?, row, id).await?;
        links(db)
            .update_one(owned(row), doc! {"$pull":{"ack":id}})
            .await?;
        return Ok(Some(Duration::ZERO));
    }
    let Some(d) = row.pending.first() else {
        if row.terminal && row.parent.is_none() && row.in_flight.is_none() {
            store::close(db, row, row.reason.as_deref().unwrap_or("delivered")).await?
        }
        return Ok(None);
    };
    if d.steering {
        resolve_steering(db, row, d, revisions).await?;
        return Ok(None);
    }
    if d.turn.is_some() {
        return Ok(None);
    }
    // This is a notice for a person, never a turn input or a new
    // follow-up authority. Keep the signed part ID out of chat history
    // markers and leave the normal root-item checks below unchanged.
    if d.kind == "wait"
        && !d.queued
        && !stale(row, d)
        && row.parent.is_none()
        && row.communication.is_none()
        && answer::enabled(state)
        && waiting_questions(db, row, d, &Access::delivery(state, row, false).await?).await?
    {
        return Ok(Some(Duration::ZERO));
    }
    if part_question(row, d)
        || (d.kind == "question"
            && row.parent.is_none()
            && row.communication.is_none()
            && answer::enabled(state))
    {
        let a = Access::delivery(state, row, true).await?;
        let language = notice_language(db, row, &thread).await?;
        let Some((mut text, ask, url)) =
            Box::pin(render::owner_question(state, &a, row, d, language)).await?
        else {
            finish(db, row, d, false, revisions).await?;
            return Ok(None);
        };
        // A specialist that no longer coordinates cannot send the answer.
        let coordinates = || a.info.coordinator.as_ref() == Some(&a.creator);
        let offer = if render::answerable(&text, &ask, &url, language)
            && (!thread.is_subagent() || coordinates())
        {
            let binding = thread.is_subagent().then(|| {
                super::goals::selector(
                    [&row.user_id, &row.agent_id, &row.conversation_id],
                    &a.share,
                )
            });
            Box::pin(answer::question(state, row, &ask, binding))
                .await
                .ok()
        } else {
            None
        };
        let closed = matches!(
            ask.body,
            guild_client::contract::ask::AskBody::Question { closed: true, .. }
        );
        text.reply_instructions(language, offer.as_ref().map(answer::code), closed, &url);
        notice(db, row, d, &text, offer.as_ref()).await?;
        // Commit the transcript and receipt together before best-effort
        // external delivery. Never repeat an uncertain send on replay.
        if let Some(destination) = &row.destination {
            engine
                .question(
                    state,
                    &thread,
                    &destination.origin,
                    &text.text,
                    offer.as_ref().map_or(&d.receipt, |p| &p.id),
                )
                .await;
        }
        return Ok(None);
    }
    if stale(row, d) {
        finish(db, row, d, false, revisions).await?;
        return Ok(None);
    }
    let active = thread.active_turn.as_ref();
    let plain = notice_only(row, d);
    let target = steering_target(row, &thread).filter(|id| {
        !plain
            && !d.queued
            && !d.boundary_only
            && assistant_steering::unavailable_for(&thread, id, true).is_none()
    });
    let child = row.parent.is_some();
    let wakes = !plain && matches!(d.kind.as_str(), "terminal" | "wait" | "message");
    if child && d.kind == "message" && active.is_none() {
        return Ok(None);
    }
    // A claim or edit wakes the worker and advances the receipt. It has
    // nothing for the person and must not steer a live chat onto this item.
    if !child && d.kind == "update" {
        finish(db, row, d, false, revisions).await?;
        return Ok(None);
    }
    if target.is_none() && active.is_some() && !(child && d.kind == "terminal") {
        return Ok(Some(limits::RETURN_RETRY));
    }
    let a = Access::delivery(state, row, true).await?;
    if d.kind == "answer" && d.revision != Some(row.revision) {
        finish(db, row, d, false, revisions).await?;
        return Ok(None);
    }
    let update =
        if revisions && matches!(d.kind.as_str(), "update" | "wait" | "terminal" | "message") {
            let w = a.read(row).await?;
            let revision = revisions::revision(&w)?;
            let newest = revisions::newest(row, w.id.as_str());
            if revision < newest {
                return Err(deferred());
            }
            if revision > newest {
                revisions::snapshot(db, row, &w, false).await?;
                return Ok(None);
            }
            Box::pin(render::work_update(&a, row, d, w)).await?
        } else {
            Box::pin(render::update(&a, row, d)).await?
        };
    let Some(update) = update else {
        if d.kind == "terminal" {
            // A contradictory snapshot cannot spend the single terminal slot.
            // Reconcile the saved reference on the next authorized read.
            return Err(deferred());
        }
        finish(db, row, d, false, revisions).await?;
        return Ok(None);
    };
    let language = if update.localized() {
        notice_language(db, row, &thread).await?
    } else {
        Default::default()
    };
    let follow_up = row.communication.is_none() && !child && live(db).await?;
    if a.notice_only {
        let text = Box::pin(update.display(&a, row, false, language)).await;
        notice(db, row, d, &text, None).await?;
        return Ok(None);
    }
    if let Some(turn) = target {
        if revisions && d.kind == "terminal" && update.withheld() {
            // Synthesis has a separate budget for quoting and shortening.
            finish(db, row, d, false, revisions).await?;
            return Ok(None);
        }
        let admission = Admission {
            input: input(row, d),
            epoch: row.epoch,
            notice: Box::pin(update.display(&a, row, false, language)).await,
        };
        let result = Box::pin(engine.guide(
            state,
            row,
            turn,
            admission,
            update.attributed(&a, row, follow_up),
        ))
        .await;
        let updated = links(db).find_one(owned(row)).await?.ok_or_else(deferred)?;
        if let Some(first) = updated
            .pending
            .first()
            .filter(|p| p.steering && p.receipt == d.receipt)
        {
            if matches!(result, Ok(true)) {
                finish(db, &updated, first, true, revisions).await?;
            } else {
                resolve_steering(db, &updated, first, revisions).await?;
            }
            return Ok(None);
        }
        // No steering reservation was made (for example a deployment
        // without steering support). Wait for an eligible boundary.
        let mut filter = owned(row);
        filter.insert("pending.0.receipt", &d.receipt);
        links(db)
            .update_one(filter, doc! {"$set":{"pending.0.boundary_only":true}})
            .await?;
        return Ok(Some(limits::RETURN_RETRY));
    }
    if child && !matches!(d.kind.as_str(), "answer" | "limit") {
        finish(db, row, d, false, revisions).await?;
        return Ok(None);
    }
    if !wakes || at_limit(db, &thread).await? {
        let text = Box::pin(update.display(&a, row, wakes, language)).await;
        notice(db, row, d, &text, None).await?;
        return Ok(None);
    }
    if !d.queued {
        queue(db, row, d).await?;
    }
    let admission = Admission {
        input: input(row, d),
        epoch: row.epoch,
        notice: Box::pin(update.display(&a, row, false, language)).await,
    };
    // W19. Fetching results, labels and queueing can take time. A switch
    // since the first check leaves a notice and consumes the queued receipt.
    if !a.creator_active().await? {
        let mut queued = d.clone();
        queued.queued = true;
        notice(db, row, &queued, &admission.notice, None).await?;
        return Ok(None);
    }
    match Box::pin(engine.deliver(state, row, admission, update.attributed(&a, row, follow_up)))
        .await
    {
        Ok(true) => Ok(None),
        Err(AppError::RateLimited) => {
            let mut d = d.clone();
            d.queued = true;
            let text = Box::pin(update.display(&a, row, true, language)).await;
            notice(db, row, &d, &text, None).await?;
            Ok(None)
        }
        _ => Ok(Some(limits::RETURN_RETRY)),
    }
}
