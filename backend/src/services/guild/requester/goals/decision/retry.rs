//! Trace the same bounded owner Retry chain that admission claimed. Read
//! only routing and task metadata. A retry never supplies a new card.
use super::*;
use crate::models::execution_permission::TaskAdmission;

#[derive(serde::Deserialize)]
pub(super) struct Request {
    #[serde(rename = "_id")]
    pub id: String,
    pub retry_of: Option<String>,
    pub continuation_of: Option<String>,
}

pub(super) struct Source {
    pub card: Option<String>,
    pub task: Option<TaskAdmission>,
    pub steered: Option<Box<CardOrigin>>,
}

#[derive(serde::Deserialize)]
struct Record {
    #[serde(rename = "_id")]
    id: String,
    role: String,
    seq: i64,
    retry_of: Option<String>,
    continuation_of: Option<String>,
    execution_task: Option<TaskAdmission>,
    steering: Option<Receipt>,
}

#[derive(serde::Deserialize)]
struct Receipt {
    client_request_id: String,
    finalized: bool,
    outcome: String,
}

pub(super) async fn trace(
    db: &Database,
    c: &ChatAuthority,
    mut previous: String,
    mut input_id: String,
) -> AppResult<Source> {
    let mut successor = c.turn_id.clone().ok_or_else(invalid)?;
    let mut task = c.execution_task.clone();
    let mut steered = None;
    // The engine admits at most 32 failed ancestors. Each failed reply
    // must point forward to exactly the retry that names it.
    for _ in 0..32 {
        let rows: Vec<_> = db
            .collection::<Record>(assistant_message::COLLECTION_NAME)
            .find(
                doc! {"conversation_id":&c.conversation_id,"user_id":&c.user_id,
                "turn_id":&previous,"origin":"user","via":null,"automation_work":null,
                "platform_origin":null,"execution_pending":{"$ne":true},
                "$or":[
                    {"role":"user","author":"owner","status":"completed","steering":null},
                    {"role":"assistant","status":"failed","retry_claimed_by":&successor},
                    {"role":"event","author":null,"steering.client_request_id":{"$exists":true}}
                ]},
            )
            .projection(
                doc! {"role":1,"seq":1,"retry_of":1,"continuation_of":1,"execution_task":1,
                "steering.client_request_id":1,"steering.finalized":1,"steering.outcome":1},
            )
            .sort(doc! {"seq":1})
            .limit(limits::MAX_LIVE_INPUTS as i64 + 3)
            .await?
            .try_collect()
            .await?;
        let [input, events @ .., reply] = rows.as_slice() else {
            return Err(invalid());
        };
        if input.role != "user"
            || reply.role != "assistant"
            || input.seq >= reply.seq
            || input.retry_of != reply.retry_of
            || input.execution_task != reply.execution_task
            || events.len() > limits::MAX_LIVE_INPUTS
        {
            return Err(invalid());
        }
        // retry_context changes only the immediate parent. A formerly
        // unenrolled request can also get a fresh mark on the retry input.
        let mut expected = input.execution_task.clone();
        if let Some(parent) = &mut expected {
            parent.parent_turn_id = Some(previous.clone());
        } else if task
            .as_ref()
            .is_some_and(|t| t.parent_turn_id.is_none() && t.task.root_id == input_id)
        {
            task = None;
        }
        if task != expected {
            return Err(invalid());
        }
        task = input.execution_task.clone();
        if !events.is_empty() {
            if steered.is_some() {
                return Err(invalid());
            }
            steered = Some(Box::new(steering(db, c, &previous, events).await?));
        }
        let Some(prior) = &input.retry_of else {
            if input.continuation_of.is_some() && steered.is_some() {
                return Err(invalid());
            }
            return Ok(Source {
                card: input.continuation_of.clone(),
                task,
                steered,
            });
        };
        if input.continuation_of.is_some() {
            return Err(invalid());
        }
        successor = previous;
        previous = prior.clone();
        input_id = input.id.clone();
    }
    Err(invalid())
}

/// A result delivered during the failed owner turn has no live event
/// on Retry. Require the server's steering ledger and one original link.
/// resolve and line still check the current marker, item, route and share.
async fn steering(
    db: &Database,
    c: &ChatAuthority,
    turn: &str,
    events: &[Record],
) -> AppResult<CardOrigin> {
    let mut receipts = Vec::new();
    for e in events {
        let s = e.steering.as_ref().ok_or_else(invalid)?;
        if e.role != "event" || !s.finalized || s.outcome != "applied" {
            return Err(invalid());
        }
        receipts.push(
            s.client_request_id
                .strip_prefix("guild-")
                .ok_or_else(invalid)?
                .to_owned(),
        );
    }
    let rows: Vec<_> = db
        .collection::<Document>(guild_link::COLLECTION_NAME)
        .find(
            doc! {"conversation_id":&c.conversation_id,"user_id":&c.user_id,
            "agent_id":&c.agent_id,"credential_id":&c.api_key_id,"turn_id":turn,
            "parent":null,"communication":null,"consumed":{"$all":&receipts}},
        )
        .projection(doc! {"_id":1})
        .limit(2)
        .await?
        .try_collect()
        .await?;
    let [row] = rows.as_slice() else {
        return Err(invalid());
    };
    Ok(CardOrigin::Return {
        source_id: row.get_str("_id").map_err(|_| invalid())?.to_owned(),
        receipt_id: receipts.pop().ok_or_else(invalid)?,
    })
}
