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
    pub prior: Option<Box<Link>>,
    pub previous_turn: Option<String>,
}

/// Only the exact write being prepared or consumed can retain a card's
/// earlier scope. Discovery, reads and new cards never supply this.
pub(crate) struct Action<'a> {
    pub id: &'a str,
    pub tool: &'a str,
    pub digest: &'a str,
}

impl Action<'_> {
    fn matches(&self, card: &AssistantAcknowledgement) -> bool {
        card.id == self.id
            && card.kind == "action"
            && card.status == "allowed"
            && card.tool_name.as_deref() == Some(self.tool)
            && card.arguments_digest.as_deref() == Some(self.digest)
    }
}

/// Called under the conversation fence, both at issue and at consumption.
pub(crate) async fn capture(
    db: &Database,
    c: &ChatAuthority,
    thread: &AssistantConversation,
    action: Option<Action<'_>>,
) -> Option<Box<CardOrigin>> {
    if !eligible(c)
        || !assistant_access_policy::same_live_turn(c, thread, Utc::now())
        || !private_turn(thread, c)
    {
        return None;
    }
    Box::pin(resolve(db, c, thread, action))
        .await
        .ok()
        .map(|ctx| ctx.origin)
}

/// Render from immutable card fields so a delayed reply and its receipt
/// reconstruction agree even if the owner has since decided in the app.
pub(crate) async fn channel_reviews(
    state: &AppState,
    thread: &AssistantConversation,
    turn: &str,
    origin: &assistant_conversation::ChannelOrigin,
) -> AppResult<String> {
    let Some(agent) = &thread.agent_id else {
        return Ok(String::new());
    };
    if !access::private(thread, false) || origin.org_execution.is_some() || origin.thread.is_some()
    {
        return Ok(String::new());
    }
    let cards: Vec<_> = state
        .db
        .collection::<AssistantAcknowledgement>(ACKS)
        .find(
            doc! {"user_id":&thread.user_id,"conversation_id":&thread.id,"creation_turn_id":turn,
            "requester_agent_id":agent,"api_key_id":&thread.credential_api_key_id,
            "kind":"action","decider":"user","workspace_origin.kind":"channel",
            "confirmation.workspace_request":{"$exists":true}},
        )
        .sort(doc! {"created_at":1,"_id":1})
        .await?
        .try_collect()
        .await?;
    if cards.is_empty() {
        return Ok(String::new());
    }
    let live = access::destination(&state.db, &thread.user_id, origin).await?;
    let mut notice = String::new();
    for card in cards {
        if !matches!(card.workspace_origin.as_deref(),Some(CardOrigin::Channel{destination})
            if destination.origin == *origin && destination.binding_hash == live.binding_hash)
        {
            continue;
        }
        let Some(request) = card.confirmation.and_then(|c| c.workspace_request) else {
            continue;
        };
        let link = crate::services::assistant_links::AssistantPage::ReviewCard {
            conversation: &thread.id,
            card: &card.id,
        }
        .url(&state.config.frontend_url);
        notice.push_str(&format!("\n\n{}", card.summary));
        if let Some(title) = request.title {
            notice.push_str(&format!("\n{title}"));
        }
        notice.push('\n');
        let mut chars = request.text.chars();
        notice.extend(chars.by_ref().take(300));
        if chars.next().is_some() {
            notice.push('…');
        }
        notice.push_str(&format!("\nReview in NyxID <{link}>"));
    }
    Ok(notice)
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
    let card = db
        .collection::<AssistantAcknowledgement>(ACKS)
        .find_one(card_filter(c, &id, status))
        .await?
        .ok_or_else(invalid)?;
    if card.execution_task.as_ref() != task.as_ref().filter(|task| task.parent_turn_id.is_some()) {
        return Err(invalid());
    }
    result.card = Some(card);
    Ok(result)
}

fn card_filter(c: &ChatAuthority, id: &str, status: bson::Bson) -> Document {
    doc! {"_id":id,"conversation_id":&c.conversation_id,"user_id":&c.user_id,
    "api_key_id":&c.api_key_id,"requester_agent_id":&c.agent_id,"status":status,
    "decided_by":"user","expires_at":{"$gt":DateTime::now()},
    "invocation_id":null,"automation_work":null,"trigger_run_id":null,"voice_request_id":null}
}

pub(super) async fn resolve(
    db: &Database,
    c: &ChatAuthority,
    thread: &AssistantConversation,
    action: Option<Action<'_>>,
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
    // A verified channel reply decides a card before admission. Its user
    // message has no continuation_of. Only consider a card for this route,
    // and still check the new message's own task and live binding below.
    let card = if !continued
        && t.origin == TurnOrigin::Channel
        && let Some(a) = &action
    {
        let mut filter = card_filter(c, a.id, bson::bson!("allowed"));
        filter.insert("workspace_origin.kind", "channel");
        db.collection::<AssistantAcknowledgement>(ACKS)
            .find_one(filter)
            .await?
            .filter(|card| a.matches(card))
    } else {
        card
    };
    let exact = card
        .as_ref()
        .zip(action.as_ref())
        .is_some_and(|(card, a)| a.matches(card));
    let previous_turn = match &card {
        Some(card) => Some(card.creation_turn_id.clone().ok_or_else(invalid)?),
        None => retry_of.clone(),
    };
    let mut current = Box::pin(current_line(db, thread, steered)).await?;
    let mut message_card = None;
    let mut prior = None;
    let origin = if let Some(card) = card {
        if current.is_none()
            && card.tool_name.as_deref() == Some("nyxid__guild_send_message")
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
    } else if t.origin == TurnOrigin::Channel {
        let origin = t.asked_from.as_ref().ok_or_else(invalid)?;
        Box::new(CardOrigin::Channel {
            destination: access::destination(db, &c.user_id, origin).await?,
        })
    } else if t.origin == TurnOrigin::Event {
        let report = current.take().ok_or_else(invalid)?;
        prior = report.prior;
        report.origin
    } else {
        Box::new(CardOrigin::Owner)
    };
    match origin.as_ref() {
        CardOrigin::Return { .. } if continued => {
            prior = Some(Box::pin(recorded_line(db, thread, &origin, current.is_none())).await?);
        }
        CardOrigin::Return { .. } => {} // The live report was verified above.
        CardOrigin::Channel { destination: d } => {
            if (t.origin == TurnOrigin::Channel && t.asked_from.is_none())
                || thread
                    .channel
                    .iter()
                    .chain(thread.reply_channel.iter())
                    .chain(t.asked_from.iter())
                    .any(|ch| {
                        ch.org_execution.is_some()
                            || ch.thread.is_some()
                            || ch.platform != d.origin.platform
                            || ch.partition != d.origin.partition
                            || ch.nyxbot_channel_id != d.origin.nyxbot_channel_id
                    })
                || ((continued || exact)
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
                || thread.channel.is_some()
                || t.asked_from.is_some()
                || thread.reply_channel.is_some()
            {
                return Err(invalid());
            }
        }
    }
    if current.is_none() && prior.is_none() && thread.guild_continuation.is_some() {
        return Err(invalid());
    }
    if let Some(task) = &t.execution_task {
        let channel = match origin.as_ref() {
            CardOrigin::Channel { destination } => Some(destination),
            CardOrigin::Return { .. } => prior.as_ref().and_then(|row| row.destination.as_ref()),
            CardOrigin::Owner => None,
        };
        let audience = match &task.audience {
            Audience::Private { user_id } => user_id == &c.user_id && task.channel_source.is_none(),
            Audience::Channel { .. } => task.channel_source.as_ref().is_some_and(|source| {
                source.agent_id == c.agent_id
                    && source.conversation_id == thread.id
                    && source.key_id == c.api_key_id
                    && channel.is_some_and(|d| source.channel_id == d.origin.nyxbot_channel_id)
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
    if let Some(mut line) = current {
        if let CardOrigin::Channel { destination } = origin.as_ref()
            && line
                .prior
                .as_ref()
                .and_then(|r| r.destination.as_ref())
                .is_none_or(|d| d.binding_hash != destination.binding_hash)
        {
            return Err(invalid());
        }
        if !exact {
            line.previous_turn = previous_turn;
            return Ok(line);
        }
    }
    Ok(Context {
        origin,
        message_card,
        prior,
        previous_turn,
    })
}

/// A marker alone is not evidence. Live events must still belong to
/// this turn. A Retry instead proves its applied steering on the failed turn.
async fn current_line(
    db: &Database,
    thread: &AssistantConversation,
    steered: Option<Box<CardOrigin>>,
) -> AppResult<Option<Context>> {
    let t = thread.active_turn.as_ref().ok_or_else(invalid)?;
    let (origin, row) = if t.events.iter().any(|e| e.guild_input.is_some()) {
        if steered.is_some() {
            return Err(invalid());
        }
        let i = access::cause(thread)?.ok_or_else(invalid)?;
        let row = Box::new(Box::pin(access::source(db, thread)).await?);
        (
            Box::new(CardOrigin::Return {
                source_id: i.source_id.clone(),
                receipt_id: i.receipt_id.clone(),
            }),
            row,
        )
    } else if let Some(origin) = steered {
        let row = Box::pin(recorded_line(db, thread, &origin, true)).await?;
        (origin, row)
    } else {
        return Ok(None);
    };
    Ok(Some(Context {
        origin,
        prior: Some(row),
        message_card: None,
        previous_turn: None,
    }))
}

/// A consumed receipt on the original link is required after settlement.
/// Only a separately proven new delivery can have displaced its marker.
async fn recorded_line(
    db: &Database,
    thread: &AssistantConversation,
    origin: &CardOrigin,
    require_marker: bool,
) -> AppResult<Box<Link>> {
    let CardOrigin::Return {
        source_id,
        receipt_id,
    } = origin
    else {
        return Err(invalid());
    };
    if !live(db).await? {
        return Err(invalid());
    }
    let row = links(db)
        .find_one(
            doc! {"_id":source_id,"user_id":&thread.user_id,"parent":null,
            "communication":null,"consumed":receipt_id},
        )
        .await?
        .ok_or_else(invalid)?;
    let item = row
        .item
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or_else(invalid)?;
    if require_marker
        && thread
            .guild_continuation
            .as_ref()
            .is_none_or(|m| m.work_item_id != item || m.receipt_id != *receipt_id)
    {
        return Err(invalid());
    }
    access::local(db, &row, thread).await?;
    Ok(Box::new(row))
}

// Only for grouping creates. Authority, delivery and Stop still use the
// live turn. A card may itself have been issued on an approval or Retry.
pub(super) async fn request_turn(
    db: &Database,
    c: &ChatAuthority,
    mut turn: String,
) -> AppResult<String> {
    // Never turn a missing or excessively long chain into a fresh allowance.
    for _ in 0..64 {
        let input = db
            .collection::<retry::Request>(assistant_message::COLLECTION_NAME)
            .find_one(
                doc! {"user_id":&c.user_id, "conversation_id":&c.conversation_id,
                "turn_id":&turn, "steering":null,"role":{"$in":["user","event"]}},
            )
            .sort(doc! {"seq":1})
            .projection(doc! {"continuation_of":1,"retry_of":1})
            .await?
            .ok_or_else(invalid)?;
        turn = match (input.retry_of, input.continuation_of) {
            (None, None) => return Ok(turn),
            (Some(previous), None) => previous,
            (None, Some(id)) => db
                .collection::<Document>(ACKS)
                .find_one(
                    doc! {"_id":id,"user_id":&c.user_id,"conversation_id":&c.conversation_id,
                    "api_key_id":&c.api_key_id,"requester_agent_id":&c.agent_id},
                )
                .projection(doc! {"creation_turn_id":1})
                .await?
                .and_then(|row| row.get_str("creation_turn_id").ok().map(str::to_owned))
                .ok_or_else(invalid)?,
            _ => return Err(invalid()),
        };
    }
    Err(invalid())
}
