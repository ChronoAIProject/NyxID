//! A decision may carry an existing workspace scope. It never selects a
//! workspace or authorizes an action. Only the confirmation gate does that.
use super::*;
use crate::models::{
    assistant_acknowledgement::{AssistantAcknowledgement, COLLECTION_NAME as ACKS},
    assistant_message,
    execution_permission::{Audience, TaskRootKind},
    guild_turn::CardOrigin,
};
use crate::services::{
    assistant_access_policy, assistant_acknowledgement_service::source,
    execution_permission_channel,
};

mod retry;

#[derive(Default)]
struct Decision {
    card: Option<AssistantAcknowledgement>,
    retry_of: Option<String>,
    steered: Option<Box<CardOrigin>>,
}

pub(super) struct Context {
    pub origin: Box<CardOrigin>,
    pub message_card: Option<String>,
}

/// Called under the conversation fence, both at issue and at consumption.
pub(crate) async fn capture(
    db: &Database,
    c: &ChatAuthority,
    thread: &AssistantConversation,
) -> Option<Box<CardOrigin>> {
    if !eligible(c)
        || !assistant_access_policy::same_live_turn(c, thread, Utc::now())
        || !private_turn(thread, c)
    {
        return None;
    }
    Box::pin(resolve(db, c, thread))
        .await
        .ok()
        .map(|ctx| ctx.origin)
}

/// The browser clears the last reply channel on admission. A channel card
/// still cannot turn that thread into a private setup request.
pub(crate) async fn private_setup(db: &Database, c: &ChatAuthority) -> AppResult<bool> {
    match decision(db, c, TurnOrigin::User, &[]).await {
        Ok(d) => Ok(d.steered.is_none()
            && d.card.is_none_or(|card| {
                matches!(card.workspace_origin.as_deref(), Some(CardOrigin::Owner))
            })),
        Err(AppError::AssistantTurnRequired) => Ok(false),
        Err(e) => Err(e),
    }
}

async fn decision(
    db: &Database,
    c: &ChatAuthority,
    origin: TurnOrigin,
    events: &[assistant_conversation::AgentEvent],
) -> AppResult<Decision> {
    let mut result = Decision::default();
    let mut task = c.execution_task.clone();
    let (id, status) = match origin {
        TurnOrigin::User | TurnOrigin::Channel => {
            let input = db
                .collection::<retry::Request>(assistant_message::COLLECTION_NAME)
                .find_one(
                    doc! {"conversation_id":&c.conversation_id,"user_id":&c.user_id,
                    "turn_id":&c.turn_id,"role":"user","author":"owner","steering":null},
                )
                .projection(doc! {"continuation_of":1,"retry_of":1})
                .await?
                .ok_or_else(invalid)?;
            let card = if let Some(previous) = input.retry_of {
                if origin != TurnOrigin::User || input.continuation_of.is_some() {
                    return Err(invalid());
                }
                result.retry_of = Some(previous.clone());
                let source = Box::pin(retry::trace(db, c, previous, input.id)).await?;
                task = source.task;
                result.steered = source.steered;
                source.card
            } else {
                input.continuation_of
            };
            let Some(id) = card else {
                if task.is_some_and(|t| t.parent_turn_id.is_some()) {
                    return Err(invalid());
                }
                return Ok(result);
            };
            (id, bson::bson!({"$in":["allowed","used"]}))
        }
        TurnOrigin::Event if !c.workspace_report() => {
            let [e] = events else {
                return Err(invalid());
            };
            let id = e
                .question_key
                .as_deref()
                .and_then(|key| key.strip_prefix(source::DENIAL_PREFIX))
                .ok_or_else(invalid)?;
            if e.kind != "action_denied" || !e.bound || e.guild_input.is_some() {
                return Err(invalid());
            }
            (id.to_owned(), bson::bson!("denied"))
        }
        _ => return Ok(result),
    };
    let card = db.collection::<AssistantAcknowledgement>(ACKS)
        .find_one(doc! {"_id":id,"conversation_id":&c.conversation_id,"user_id":&c.user_id,
            "api_key_id":&c.api_key_id,"requester_agent_id":&c.agent_id,"status":status,
            "decided_by":"user","expires_at":{"$gt":DateTime::now()},
            "invocation_id":null,"automation_work":null,"trigger_run_id":null,"voice_request_id":null})
        .await?.ok_or_else(invalid)?;
    if card.execution_task.as_ref() != task.as_ref().filter(|task| task.parent_turn_id.is_some()) {
        return Err(invalid());
    }
    result.card = Some(card);
    Ok(result)
}

pub(super) async fn resolve(
    db: &Database,
    c: &ChatAuthority,
    thread: &AssistantConversation,
) -> AppResult<Context> {
    let t = thread.active_turn.as_ref().ok_or_else(invalid)?;
    if thread.guild_run_id.is_some() || t.guild.is_some() {
        return Err(invalid());
    }
    match (&c.guild, t.origin) {
        (Some(Authority::Report), TurnOrigin::Event) if report_only(thread) => {}
        (None, TurnOrigin::User | TurnOrigin::Channel)
            if t.events.iter().all(|e| e.guild_input.is_some()) => {}
        (None, TurnOrigin::Event) => {} // Only the exact denial event below.
        _ => return Err(invalid()),
    }
    if c.execution_task != t.execution_task {
        return Err(invalid());
    }
    let Decision {
        card,
        retry_of,
        steered,
    } = decision(db, c, t.origin, &t.events).await?;
    if retry_of != t.retry_of {
        return Err(invalid());
    }
    let continued = card.is_some();
    let mut message_card = None;
    let origin = if let Some(card) = card {
        if card.tool_name.as_deref() == Some("nyxid__guild_send_message")
            && card.status != "denied"
            && (thread.guild_continuation.is_some()
                || t.execution_task
                    .as_ref()
                    .is_some_and(|task| task.parent_turn_id.is_some()))
        {
            if card.status != "allowed" {
                return Err(invalid());
            }
            message_card = Some(card.id);
        }
        card.workspace_origin.ok_or_else(invalid)?
    } else if let Some(origin) = steered {
        origin
    } else if let Some(i) = access::cause(thread)? {
        Box::new(CardOrigin::Return {
            source_id: i.source_id.clone(),
            receipt_id: i.receipt_id.clone(),
        })
    } else if t.origin == TurnOrigin::Channel {
        let origin = t.asked_from.as_ref().ok_or_else(invalid)?;
        Box::new(CardOrigin::Channel {
            destination: access::destination(db, &c.user_id, origin).await?,
        })
    } else {
        Box::new(CardOrigin::Owner)
    };
    match origin.as_ref() {
        CardOrigin::Return {
            receipt_id,
            source_id,
        } => {
            if thread
                .guild_continuation
                .as_ref()
                .is_none_or(|m| &m.receipt_id != receipt_id)
                || (t.events.iter().any(|e| e.guild_input.is_some())
                    && !access::cause(thread)?
                        .is_some_and(|i| &i.source_id == source_id && &i.receipt_id == receipt_id))
            {
                return Err(invalid());
            }
        }
        CardOrigin::Channel { destination: d } => {
            if thread.guild_continuation.is_some()
                || thread
                    .channel
                    .iter()
                    .chain(thread.reply_channel.iter())
                    .chain(t.asked_from.iter())
                    .any(|ch| {
                        ch.platform != d.origin.platform
                            || ch.partition != d.origin.partition
                            || ch.nyxbot_channel_id != d.origin.nyxbot_channel_id
                    })
                || (continued
                    && access::destination(db, &c.user_id, &d.origin)
                        .await?
                        .binding_hash
                        != d.binding_hash)
            {
                return Err(invalid());
            }
        }
        CardOrigin::Owner => {
            if t.origin == TurnOrigin::Channel
                || thread.guild_continuation.is_some()
                || thread.channel.is_some()
                || t.asked_from.is_some()
                || thread.reply_channel.is_some()
            {
                return Err(invalid());
            }
        }
    }
    if let Some(task) = &t.execution_task {
        let audience = match &task.audience {
            Audience::Private { user_id } => user_id == &c.user_id && task.channel_source.is_none(),
            Audience::Channel { .. } => task.channel_source.as_ref().is_some_and(|source| {
                source.agent_id == c.agent_id
                    && source.conversation_id == thread.id
                    && source.key_id == c.api_key_id
                    && matches!(origin.as_ref(), CardOrigin::Channel { destination }
                         if source.channel_id == destination.origin.nyxbot_channel_id)
            }),
            Audience::Group { .. } => false,
        };
        if !audience
            || task.cancelled
            || task.task.root_kind != TaskRootKind::Message
            || task.actor_user_id != c.user_id
            || task.hard_deadline <= Utc::now()
            || (task.parent_turn_id.is_some() && !continued && retry_of.is_none())
        {
            return Err(invalid());
        }
        if task.channel_source.is_some() {
            Box::pin(execution_permission_channel::check(db, task)).await?;
        }
    }
    Ok(Context {
        origin,
        message_card,
    })
}

/// A delivered result no longer has a live event on a browser continuation.
/// Check the consumed receipt on its original link, including the exact
/// generation and private reply route. History alone is never authority.
pub(super) async fn line(
    db: &Database,
    thread: &AssistantConversation,
    origin: &CardOrigin,
) -> AppResult<Option<Box<Link>>> {
    let CardOrigin::Return {
        source_id,
        receipt_id,
    } = origin
    else {
        return Ok(None);
    };
    if thread
        .active_turn
        .as_ref()
        .is_some_and(|t| t.events.iter().any(|e| e.guild_input.is_some()))
    {
        return Ok(Some(Box::new(Box::pin(access::source(db, thread)).await?)));
    }
    let mark = thread.guild_continuation.as_ref().ok_or_else(invalid)?;
    if !live(db).await? || mark.work_item_id.is_empty() || mark.receipt_id != *receipt_id {
        return Err(invalid());
    }
    let row = links(db)
        .find_one(
            doc! {"_id":source_id,"user_id":&thread.user_id,"parent":null,
            "item":&mark.work_item_id,"communication":null,"consumed":receipt_id},
        )
        .await?
        .ok_or_else(invalid)?;
    access::local(db, &row, thread).await?;
    Ok(Some(Box::new(row)))
}
