//! A new claim can run a new turn. The old epoch never regains authority.
use super::*;
use crate::models::{assistant_message, guild_event::Receipt};
use crate::services::channel_supplemental_delivery::settled_reply_filter;

pub(super) const ACTIONS: &str = "interrupted_actions";
pub(super) const LIMIT: &str = "repeat_limit";

pub(super) async fn require_ready(db: &Database) -> AppResult<()> {
    if !registration::capability_ready(db, super::super::RECOVERY_READINESS).await? {
        return Err(AppError::SecurityReadinessUnavailable);
    }
    Ok(())
}

// The normal stop/settlement transaction freezes the activity ledger. The
// count includes evicted entries and increments before tool dispatch. Neither
// empty model text nor a missing reply is evidence that a repeat is safe.
pub(super) async fn guarded(db: &Database, row: &Run) -> AppResult<Option<&'static str>> {
    // A child reservation is itself a durable action. It can outlive the
    // turn that made it, including through later synthesis rounds.
    if row.checkpoint.is_some()
        || row.question_pending
        || row.question_id.is_some()
        || row.card.is_some()
        || row.has_children
        || row.finish_attempt > 0
        || !row.previous_turns.is_empty()
    {
        return Ok(Some(ACTIONS));
    }
    let (Some(thread), Some(turn)) = (&row.conversation_id, &row.turn_id) else {
        return Ok(Some(ACTIONS));
    };
    let mut filter = settled_reply_filter(&row.user_id, thread, turn);
    filter.extend(
        doc! {"activity_count":0,"activity_total":0,"activities":{"$size":0},
        "turn_metadata.timing.tool_calls":{"$in":[0,null]}},
    );
    if db
        .collection::<Document>(assistant_message::COLLECTION_NAME)
        .find_one(filter)
        .projection(doc! {"_id":1})
        .await?
        .is_none()
    {
        return Ok(Some(ACTIONS));
    }
    Ok((row.repeats >= limits::MAX_AUTOMATIC_REPEATS).then_some(LIMIT))
}

pub(super) async fn lost_reply(db: &Database, row: &Run) -> AppResult<bool> {
    let mut filter = settled_reply_filter(
        &row.user_id,
        row.conversation_id.as_deref().ok_or_else(invalid)?,
        row.turn_id.as_deref().ok_or_else(invalid)?,
    );
    filter.insert("error_code", "turn_lost");
    Ok(db
        .collection::<Document>(assistant_message::COLLECTION_NAME)
        .find_one(filter)
        .projection(doc! {"_id":1})
        .await?
        .is_some())
}

// The only exception for uncertain actions is a person resuming our
// authorization pause. A generic restart also covers archive and agent moves.
// Use signed positions, not arrival order, and never retain the person's ID.
async fn resumed(db: &Database, row: &Run, prior: &Run) -> AppResult<bool> {
    let events = db.collection::<Receipt>(guild_event::COLLECTION_NAME);
    let mut filter = doc! {"runtime_id":&row.runtime_id,"workspace_id":&row.workspace_id,
    "route.item":&row.item,"event_type":"work_item.moved",
    "sequence":{"$gt":prior.sequence,"$lt":row.sequence}};
    let mut resume = filter.clone();
    resume.insert("route.member_resume", true);
    let Some(event) = events.find_one(resume).sort(doc! {"sequence":-1}).await? else {
        return Ok(false);
    };
    filter.insert(
        "sequence",
        doc! {"$gt":prior.sequence,"$lt":event.identity.sequence},
    );
    let Some(wait) = events
        .find_one(filter)
        .sort(doc! {"sequence":-1})
        .await?
        .and_then(|r| r.route)
    else {
        return Ok(false);
    };
    let (Some(run), Some(fence), true) = (wait.run, wait.fence, wait.authorization_pause) else {
        return Ok(false);
    };
    if prior.fence.is_none_or(|f| f > fence) || row.fence.is_none_or(|f| f <= fence) {
        return Ok(false);
    }
    Ok(jobs(db)
        .find_one(
            doc! {"runtime_id":&row.runtime_id,"workspace_id":&row.workspace_id,
            "item":&row.item,"run_id":run,"fence":fence,"restart_pause":true},
        )
        .await?
        .is_some())
}

pub(super) async fn prepare(db: &Database, row: &Run) -> AppResult<Run> {
    // The remote claim fence increases for the life of the item. A declined
    // claim or a release while waiting for capacity cannot hide an admission.
    let Some(prior) = jobs(db)
        .find_one(doc! {"workspace_id":&row.workspace_id,"item":&row.item,
        "phase":{"$in":["waiting","ended"]},"admitted_at":{"$type":"date"}})
        .sort(doc! {"fence":-1})
        .await?
    else {
        return Ok(row.clone());
    };
    if prior.fence.is_none() || prior.fence >= row.fence {
        return Err(invalid());
    }
    if prior.reason.as_deref() == Some(authorization::WAIT) {
        return authorization::prepare(db, row, &prior).await;
    }
    // Only a matching finish acknowledgement ends an admitted run with
    // one of these codes. A permanent failure closes the item, so a later
    // offer is a deliberate start. Unknown outcomes stay guarded.
    if matches!(
        prior.reason.as_deref(),
        Some(
            "submitted"
                | "turn_failed"
                | "cannot_complete"
                | "confirmation_required"
                | "timeout"
                | "delivery_timeout"
                | "access_lost"
                | "input_unavailable"
                | "child_unavailable"
        )
    ) {
        return Ok(row.clone());
    }
    require_ready(db).await?;
    let mut fields = Document::new();
    if !resumed(db, row, &prior).await? {
        let stop = guarded(db, &prior).await?;
        let repeats = prior
            .repeats
            .saturating_add(1)
            .min(limits::MAX_AUTOMATIC_REPEATS);
        fields.extend(doc! {"repeats":repeats,"reason":stop});
    }
    if row.owner_kind.is_person()
        && prior.owner_kind == row.owner_kind
        && prior.user_id == row.user_id
        && prior.agent_id == row.agent_id
        && prior.runtime_id == row.runtime_id
        && prior.remote_id == row.remote_id
        && input::role_generation(&prior) < input::role_generation(row)
        && store::observed(db, row).await?.is_some_and(|share| {
            share
                .ended_generation
                .is_none_or(|end| end < input::role_generation(&prior))
        })
    {
        fields.insert("role_generation", input::role_generation(&prior));
    }
    if fields.is_empty() {
        return Ok(row.clone());
    }
    let mut filter = store::local(row);
    filter.extend(doc! {"phase":"held","reason":null});
    jobs(db)
        .find_one_and_update(filter, doc! {"$set":fields})
        .return_document(mongodb::options::ReturnDocument::After)
        .await?
        .ok_or_else(invalid)
}
