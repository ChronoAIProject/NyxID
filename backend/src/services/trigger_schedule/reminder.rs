//! A reminder publishes one frozen message. Neither its target nor its source
//! identity comes from tool arguments. No assistant turn is started at fire time.
use super::*;
use crate::{
    models::{
        assistant_agent::{AssistantAgent, COLLECTION_NAME as AGENTS},
        assistant_conversation::{
            AssistantConversation, COLLECTION_NAME as THREADS, ChannelOrigin, TurnOrigin,
        },
        assistant_message::COLLECTION_NAME as MESSAGES,
        channel_thread::ThreadSenderKind,
        nyxbot_channel::{NyxbotThread, THREADS_COLLECTION_NAME as CHATS},
        trigger::{AssistantTargetOwner, Reminder, ReminderChat, TriggerVerification},
        trigger_schedule::{DeliverTo, ScheduleKind, ScheduleSpec, ScheduleState},
    },
    services::{
        assistant_acknowledgement_service::{self as acks, ChatAuthority},
        assistant_group_task, assistant_nyxagent as engine, assistant_settings_service as settings,
        org_agent_service, org_channel_service, transaction_service, trigger_service,
    },
};
use chrono::{FixedOffset, Months, NaiveDateTime, TimeZone};
use chrono_tz::Tz;
use serde_json::{Value, json};

pub const TOOL: &str = "reminder";
pub const DUE: &str = "reminder_at";
const MAX_PER_MESSAGE: usize = 5;

fn invalid(message: &str) -> AppError {
    AppError::ValidationError(message.into())
}

fn unavailable() -> AppError {
    AppError::Forbidden("Reminders require the person's own message in this chat".into())
}

pub fn requested(name: &str, args: &Value) -> bool {
    name == TOOL || (name == "create_schedule" && args["reminder"] == true)
}

pub fn eligible(chat: &ChatAuthority) -> bool {
    chat.turn_live
        && !chat.turn_stopped
        && !chat.guest
        && chat.confirmation_policy.is_none()
        && !chat.collaboration_thread
        && chat.guild.is_none()
        && chat.report_to.is_none()
        && chat.automation_work.is_none()
        && !chat.invocation_controlled
        && !chat.platform_thread
        && !chat.execution_voice_task
        && chat.channel_adapter_origin.is_none()
        && chat.platform_origin.is_none()
        && chat.invocation_id.is_none()
        && chat.channel_guest.is_none()
        && !chat.org_agent_access.as_ref().is_some_and(|a| {
            a.shared().is_some()
                || a.workspace().is_some()
                || a.channel().is_some_and(|c| c.execution().guest)
        })
}

fn source(row: &AssistantConversation) -> AppResult<Option<&ChannelOrigin>> {
    let turn = engine::live_turn(row, Utc::now()).ok_or_else(unavailable)?;
    if row.guest_turn
        || row.automation_thread
        || row.shared_agent_thread
        || row.collaboration.is_some()
        || row.guild_run_id.is_some()
        || row.guild_continuation.is_some()
        || row.invocation_controlled
        || row.voice_parent_conversation_id.is_some()
        || row.platform_thread.is_some()
        || turn.stop_requested
        || turn.report_to.is_some()
        || turn.trigger_run_id.is_some()
        || turn.automation_work.is_some()
        || turn.channel_guest.is_some()
        || turn.guild.is_some()
        || turn.invocation_id.is_some()
        || turn.channel_adapter_origin.is_some()
        || turn.voice_request_id.is_some()
        || turn.platform_origin.is_some()
    {
        return Err(unavailable());
    }
    match turn.origin {
        TurnOrigin::User
            if row.group_id.is_none()
                && row.channel.is_none()
                && turn.asked_from.is_none()
                && turn.channel_context.is_none() =>
        {
            Ok(None)
        }
        TurnOrigin::Group
            if row.group_id.is_some()
                && turn.group_task_source.is_some()
                && row.agent_owner_id.is_none() =>
        {
            Ok(None)
        }
        TurnOrigin::Channel if row.group_id.is_none() => {
            let origin = turn.asked_from.as_ref().ok_or_else(unavailable)?;
            let context = turn.channel_context.as_ref().ok_or_else(unavailable)?;
            if context.guest
                || !context.original_message
                || context.sender_kind != ThreadSenderKind::Human
                || context.channel_id != origin.nyxbot_channel_id
                || context.channel_guest.is_some()
                || context.org_origin.as_deref() != origin.org_execution.as_ref().map(|_| origin)
                || origin
                    .org_execution
                    .as_ref()
                    .is_some_and(|e| e.guest || e.actor_id != row.user_id)
            {
                return Err(unavailable());
            }
            Ok(Some(origin))
        }
        _ => Err(unavailable()),
    }
}

pub fn time_note(row: &AssistantConversation, timezone: Option<&str>) -> String {
    if source(row).is_err() {
        return String::new();
    }
    let Some(zone) = timezone.and_then(|z| z.parse::<Tz>().ok()) else {
        return format!(
            "\nReminder reference time {} (UTC). Owner timezone unknown. Use in_minutes for elapsed time. For a clock time or day without an explicit zone or offset, ask “Which city are you in?” then use owner_timezone (IANA). Never assume UTC or invent an offset.",
            Utc::now().to_rfc3339()
        );
    };
    format!(
        "\nReminder reference time {} ({}).",
        Utc::now().with_timezone(&zone).to_rfc3339(),
        zone
    )
}

pub fn audience(bot: &str, chat: &NyxbotThread) -> String {
    crate::services::mcp_service::canonical_sha256(json!([
        bot,
        chat.channel_id,
        chat.id,
        chat.partition,
        chat.platform_chat_id,
        chat.platform_thread_id,
        chat.telegram_topic,
        chat.follow.binding_generation
    ]))
}

/// A recovered channel send may follow admission by several minutes. Retained
/// thread history alone is insufficient authority to speak for a removed bot.
pub async fn check_sender(db: &Database, run: &TriggerRun, agent: &str) -> AppResult<()> {
    engine::require_enabled(db, &run.user_id).await?;
    let owner = run
        .org_specialist_owner_id
        .as_deref()
        .unwrap_or(&run.user_id);
    let active = db
        .collection::<Document>(crate::models::user::COLLECTION_NAME)
        .find_one(doc! {"_id":&run.user_id,"is_active":true})
        .projection(doc! {"_id":1})
        .await?
        .is_some();
    if !active
        || db
            .collection::<Document>(AGENTS)
            .find_one(doc! {"_id":agent,"user_id":owner,"destroyed_at":null})
            .projection(doc! {"_id":1})
            .await?
            .is_none()
    {
        return Err(unavailable());
    }
    Ok(())
}

pub async fn transport_owner(
    db: &Database,
    actor: &str,
    agent: &str,
    origin: &ChannelOrigin,
) -> AppResult<String> {
    if origin.org_execution.is_some() {
        let access = org_channel_service::validate(db, origin, actor, agent).await?;
        let channel = access.channel().ok_or_else(unavailable)?;
        if channel.execution().guest {
            return Err(unavailable());
        }
        Ok(channel.channel().user_id.clone())
    } else {
        Ok(actor.to_owned())
    }
}

struct Due {
    local: DateTime<FixedOffset>,
    zone: String,
    initialize: Option<Tz>,
}

fn due(
    args: &Value,
    owner: Option<&str>,
    saved: Option<&str>,
    start: DateTime<Utc>,
) -> AppResult<Due> {
    let saved = saved.map(compute::timezone).transpose()?;
    let owner = owner.map(compute::timezone).transpose()?;
    let explicit = args["timezone"]
        .as_str()
        .map(compute::timezone)
        .transpose()?;
    if owner.is_some() && saved.is_some() && owner != saved {
        return Err(invalid(
            "A timezone is already saved. Use timezone for a different clock zone on this reminder only.",
        ));
    }
    if owner.is_some() && explicit.is_some() {
        return Err(invalid("Use either owner_timezone or a one-off timezone"));
    }
    let zone = explicit.or(saved).or(owner);
    let at = match (args["at"].as_str(), args["in_minutes"].as_i64()) {
        (Some(s), None) => {
            match DateTime::parse_from_rfc3339(s) {
                Ok(at) => at,
                Err(_) => {
                    let zone = zone.ok_or_else(|| invalid(
                        "No change saved. Ask only “Which city are you in?” Then retry with owner_timezone (IANA) and the local date and time. Never guess an offset."
                    ))?;
                    let local = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S")
                        .or_else(|_| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M"))
                        .map_err(|_| invalid("Use a local date and time or RFC3339 timestamp"))?;
                    zone.from_local_datetime(&local)
                        .single()
                        .ok_or_else(|| invalid("Ambiguous or nonexistent local time. Supply an explicit UTC offset"))?
                        .fixed_offset()
                }
            }
        }
        (None, Some(_)) if owner.is_some() || explicit.is_some() => {
            return Err(invalid("Use in_minutes without a timezone"));
        }
        (None, Some(n)) => Duration::try_minutes(n)
            .and_then(|d| start.checked_add_signed(d))
            .ok_or_else(|| invalid("A reminder cannot be more than one year away"))?
            .fixed_offset(),
        _ => return Err(invalid("Specify exactly one of at or in_minutes")),
    };
    let instant = date(at.to_utc()).to_chrono();
    check_time(instant)?;
    let (local, zone) = match zone {
        Some(tz) => (
            instant.with_timezone(&tz).fixed_offset(),
            tz.name().to_owned(),
        ),
        None if at.offset().local_minus_utc() == 0 => (instant.fixed_offset(), "UTC".into()),
        None => (
            instant.with_timezone(at.offset()),
            format!("UTC{}", at.offset()),
        ),
    };
    Ok(Due {
        local,
        zone,
        initialize: owner.filter(|_| saved.is_none()),
    })
}

fn check_time(at: DateTime<Utc>) -> AppResult<()> {
    let now = Utc::now();
    if at <= now {
        return Err(invalid("The reminder must be in the future"));
    }
    if at > now + Months::new(12) {
        return Err(invalid("A reminder cannot be more than one year away"));
    }
    Ok(())
}

fn schedule(at: DateTime<Utc>) -> ScheduleSpec {
    ScheduleSpec {
        timing: ScheduleKind::At { at },
        start: None,
        end: None,
        max_runs: Some(1),
        grace_seconds: None,
    }
}

enum Change {
    Create(String),
    Move,
    Cancel,
}

pub struct Prepared {
    request: String,
    group_source_id: Option<String>,
    latest: bool,
    change: Change,
    id: String,
    due: Option<Due>,
    channel: Option<ReminderChat>,
    pub summary: String,
}

impl Prepared {
    pub fn channel(&self) -> Option<&ReminderChat> {
        self.channel
            .as_ref()
            .filter(|_| !matches!(self.change, Change::Cancel))
    }
}

fn target_filter(chat: &ChatAuthority, channel: Option<&ReminderChat>) -> Document {
    doc! {"user_id":&chat.user_id,"source":"schedule","reminder.agent_id":&chat.agent_id,
    "reminder.thread_id":&chat.conversation_id,"reminder.group_id":&chat.execution_group_id,
    "reminder.channel.audience":channel.map(|c|&c.audience), "schedule_state.occurrences":0}
}

pub async fn prepare(
    db: &Database,
    chat: &ChatAuthority,
    name: &str,
    args: &mut Value,
) -> AppResult<Prepared> {
    if !eligible(chat) {
        return Err(unavailable());
    }
    let row = engine::get(db, &chat.user_id, &chat.conversation_id).await?;
    let origin = source(&row)?;
    let turn = row.active_turn.as_ref().ok_or_else(unavailable)?;
    if Some(&turn.turn_id) != chat.turn_id.as_ref()
        || row.agent_id.as_ref() != Some(&chat.agent_id)
        || row.credential_api_key_id != chat.api_key_id
        || row.role != chat.role
        || row.group_id != chat.execution_group_id
    {
        return Err(unavailable());
    }
    let channel = if let Some(origin) = origin {
        let context = turn.channel_context.as_ref().ok_or_else(unavailable)?;
        let thread = db
            .collection::<NyxbotThread>(CHATS)
            .find_one(
                doc! {"channel_id":&origin.nyxbot_channel_id,"partition":&origin.partition,
                "record_scope":{"$ne":"platform_thread"}},
            )
            .await?
            .ok_or_else(unavailable)?;
        if origin.thread.as_ref().is_some_and(|bound| {
            bound.guest
                || bound.child_id != thread.id
                || bound.agent_id != chat.agent_id
                || bound.generation != thread.follow.binding_generation
        }) {
            return Err(unavailable());
        }
        Some(ReminderChat {
            chat_id: thread.id.clone(),
            origin: origin.clone(),
            audience: audience(&context.channel_bot_id, &thread),
        })
    } else {
        None
    };
    let saved = settings::get(db, &chat.user_id).await?.timezone;
    let mut request = turn.turn_id.clone();
    let mut start = turn.started_at;
    let mut group_source_id = turn
        .group_task_source
        .as_ref()
        .map(|s| s.message_id.clone());
    if let Some(ack) = args["acknowledgement_id"].as_str() {
        let card = db.collection::<Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME)
            .find_one(doc!{"_id":ack,"user_id":&chat.user_id,"conversation_id":&row.id,"api_key_id":&chat.api_key_id,
                "tool_name":format!("nyxid__{name}"),"kind":"action"})
            .projection(doc!{"requested_turn_id":1}).await?.ok_or_else(unavailable)?;
        request = card
            .get_str("requested_turn_id")
            .map_err(|_| unavailable())?
            .to_owned();
        let original = db
            .collection::<Document>(MESSAGES)
            .find_one(
                doc! {"user_id":&chat.user_id,"conversation_id":&row.id,"turn_id":&request,
                "role": if row.group_id.is_some() {"group"} else {"user"}, "steering":null},
            )
            .projection(doc! {"created_at":1,"turn_metadata.group_source_id":1})
            .await?
            .ok_or_else(unavailable)?;
        if row.group_id.is_some() {
            // A confirmation is itself a new group post. Keep the original
            // request bound to the card and shared by all its responders.
            group_source_id = Some(
                original
                    .get_document("turn_metadata")
                    .and_then(|m| m.get_str("group_source_id"))
                    .map_err(|_| unavailable())?
                    .to_owned(),
            );
        }
        start = original
            .get_datetime("created_at")
            .map_err(|_| unavailable())?
            .to_chrono();
    }
    // Personal group responders have different turn IDs and start times.
    // Their reference instant and request identity belong to the owner post.
    if let Some(source) = &group_source_id {
        let message = db
            .collection::<Document>(crate::models::assistant_group::MESSAGES_COLLECTION_NAME)
            .find_one(
                doc! {"_id":source,"user_id":&row.user_id,"group_id":&row.group_id,
                "role":"user","owner_task_source":true,"recipient_agent_ids":&row.agent_id},
            )
            .projection(doc! {"created_at":1})
            .await?
            .ok_or_else(unavailable)?;
        start = message
            .get_datetime("created_at")
            .map_err(|_| unavailable())?
            .to_chrono();
    }
    let (input, text) = if name == "create_schedule" {
        if !chat.is_orchestrator()
            || args.as_object().ok_or_else(unavailable)?.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "label"
                        | "instruction"
                        | "schedule"
                        | "reminder"
                        | "owner_timezone"
                        | "acknowledgement_id"
                )
            })
            || args["schedule"]["kind"] != "at"
            || args["schedule"].as_object().is_none_or(|o| {
                o.iter().any(|(key, value)| {
                    !(matches!(key.as_str(), "at" | "in_minutes" | "timezone" | "kind")
                        || key == "max_runs" && value == 1)
                })
            })
        {
            return Err(invalid(
                "A reminder accepts only a one-time at schedule in this chat",
            ));
        }
        (&args["schedule"], args["instruction"].as_str())
    } else {
        (&*args, args["text"].as_str())
    };
    let mut cancelled = None;
    let resolve = || {
        due(
            input,
            args["owner_timezone"].as_str(),
            saved.as_deref(),
            start,
        )
    };
    let (change, id, due) = match (
        text,
        args["cancel_id"].as_str(),
        args["reschedule_id"].as_str(),
    ) {
        (Some(text), None, None) if !text.trim().is_empty() && text.len() <= 8192 => {
            let at = resolve()?;
            let id = Uuid::new_v5(
                &Uuid::NAMESPACE_URL,
                json!([
                    "reminder",
                    chat.user_id,
                    row.group_id.as_ref().unwrap_or(&row.id),
                    group_source_id.as_ref().unwrap_or(&request),
                    at.local.timestamp_millis(),
                    text
                ])
                .to_string()
                .as_bytes(),
            )
            .to_string();
            (Change::Create(text.into()), id, Some(at))
        }
        (None, cancel, reschedule) if cancel.is_some() != reschedule.is_some() => {
            let mut filter = target_filter(chat, channel.as_ref());
            let id = cancel.or(reschedule).ok_or_else(unavailable)?;
            if id != "latest" {
                filter.insert("_id", id);
            }
            let target = db
                .collection::<Trigger>(TRIGGERS)
                .find_one(filter)
                .sort(doc! {"created_at":-1,"_id":1})
                .await?
                .ok_or_else(|| invalid("No matching pending reminder in this chat"))?;
            if cancel.is_some() {
                if ["at", "in_minutes", "timezone", "owner_timezone"]
                    .iter()
                    .any(|key| args.get(*key).is_some())
                {
                    return Err(invalid("Cancel with only cancel_id"));
                }
                if let Some(crate::models::trigger_schedule::ScheduleKind::At { at }) =
                    target.schedule.map(|s| s.timing)
                {
                    let zone = saved
                        .as_deref()
                        .and_then(|zone| zone.parse::<Tz>().ok())
                        .unwrap_or(Tz::UTC);
                    cancelled = Some(format!(
                        "{} ({})",
                        at.with_timezone(&zone).fixed_offset(),
                        zone.name()
                    ));
                }
                (Change::Cancel, target.id, None)
            } else {
                (Change::Move, target.id, Some(resolve()?))
            }
        }
        _ => {
            return Err(invalid(
                "Use text (1–8192 bytes) and a time, cancel_id alone or reschedule_id and a time",
            ));
        }
    };
    // Bind the server-resolved chat, instant and exact cancellation target to the card.
    args["_reminder"] = json!([
        id,
        due.as_ref().map(|d| d.local.to_utc()),
        channel.as_ref().map(|c| &c.audience),
        group_source_id
    ]);
    let summary = match (&change, &due) {
        (Change::Cancel, _) => cancelled.map_or_else(
            || "Cancel the reminder in this chat".to_owned(),
            |when| format!("Cancel the reminder in this chat for {when}"),
        ),
        (_, Some(at)) => format!(
            "{} a reminder in this chat for {} ({}){}",
            if matches!(change, Change::Move) {
                "Move"
            } else {
                "Set"
            },
            at.local,
            at.zone,
            if at.initialize.is_some() {
                " and save this timezone"
            } else {
                ""
            }
        ),
        _ => unreachable!(),
    };
    Ok(Prepared {
        request,
        group_source_id,
        latest: args["cancel_id"] == "latest" || args["reschedule_id"] == "latest",
        change,
        id,
        due,
        channel,
        summary,
    })
}

// Old readers see an unassigned assistant delivery with an empty instruction.
// Only the owner projection and reminder-aware scheduler resolve this sender.
pub fn project(trigger: &mut Trigger) {
    if let Some(r) = &trigger.reminder
        && let TriggerDelivery::Assistant {
            agent_id,
            instruction,
            deliver_to,
            ..
        } = &mut trigger.delivery
    {
        agent_id.clone_from(&r.agent_id);
        instruction.clone_from(&r.text);
        *deliver_to = r
            .channel
            .as_ref()
            .map_or(DeliverTo::Thread, |c| DeliverTo::Chat {
                chat_id: c.chat_id.clone(),
            });
    }
}

pub async fn execute(db: &Database, chat: &ChatAuthority, prepared: &Prepared) -> AppResult<Value> {
    let event = transaction_service::run_db_only(db, &(db, chat, prepared), |tx, (db, chat, p)| {
        Box::pin(execute_in_session(db, chat, p, tx))
    })
    .await?;
    if let Some(event) = event {
        audit(
            db,
            &chat.user_id,
            event,
            doc! {"trigger_id":&prepared.id,"source":"schedule","delivery_type":"assistant"},
        )
        .await;
    }
    let Some(at) = &prepared.due else {
        return Ok(json!({"cancelled":prepared.id}));
    };
    Ok(
        json!({"id":prepared.id,"at":at.local.to_rfc3339(),"timezone":at.zone,
        "instructions":"Confirm the returned local date and time with the city or zone name in this chat. Delivery is still pending."}),
    )
}

async fn bind_input(
    db: &Database,
    row: &AssistantConversation,
    request: &Prepared,
    tx: &mut ClientSession,
) -> AppResult<()> {
    // All responders to a personal group post share the same first-party
    // input. Two agents must not each schedule a copy of the same reminder.
    let (collection, mut input) = if let Some(group) = &row.group_id {
        let source = request.group_source_id.as_deref().ok_or_else(unavailable)?;
        (
            crate::models::assistant_group::MESSAGES_COLLECTION_NAME,
            doc! {
                "_id":source, "user_id":&row.user_id, "collaboration":null, "org_group":{"$ne":true},
                "group_id":group, "role":"user","owner_task_source":true,
                "recipient_agent_ids":&row.agent_id,
            },
        )
    } else {
        (
            MESSAGES,
            doc! {
                "conversation_id":&row.id, "user_id":&row.user_id,
                "turn_id":&request.request, "role":"user", "author":"owner", "steering":null,
            },
        )
    };
    let messages = db.collection::<Document>(collection);
    let update = match request.change {
        Change::Create(_) => {
            // This read and the append share the trigger transaction. Concurrent
            // writers conflict on the input and recheck the bound after retry.
            let stored = messages
                .find_one(input.clone())
                .projection(doc! {"reminder_id":1,"reminder_ids":1})
                .session(&mut *tx)
                .await?
                .ok_or_else(unavailable)?;
            let mut update = doc! {"$push":{"reminder_ids":&request.id}};
            if let Ok(ids) = stored.get_array("reminder_ids") {
                if ids
                    .iter()
                    .any(|id| id.as_str() == Some(request.id.as_str()))
                {
                    return Err(invalid("This reminder is no longer pending for this agent"));
                }
                if ids.len() >= MAX_PER_MESSAGE {
                    return Err(invalid("One message can set at most five reminders"));
                }
            } else if stored.contains_key("reminder_id") {
                // A single-ID replica already acted. Its marker may outlive
                // the trigger and cannot identify the original text or time.
                return Err(invalid("This earlier request already set a reminder"));
            } else {
                // A single-ID replica must also see that this input was used.
                update.insert("$set", doc! {"reminder_id":&request.id});
            }
            update
        }
        Change::Cancel => {
            input.insert("cancelled_reminder_id", bson::Bson::Null);
            doc! {"$set":{"cancelled_reminder_id":&request.id}}
        }
        Change::Move => {
            input.insert("moved_reminder_id", doc! {"$in":[null,&request.id]});
            doc! {"$set":{"moved_reminder_id":&request.id}}
        }
    };
    let saved = messages.update_one(input, update).session(tx).await?;
    if saved.matched_count != 1 {
        return Err(unavailable());
    }
    Ok(())
}

async fn execute_in_session(
    db: &Database,
    chat: &ChatAuthority,
    p: &Prepared,
    tx: &mut ClientSession,
) -> AppResult<Option<&'static str>> {
    let (row, _, _) = Box::pin(acks::fence(db, chat, tx)).await?;
    if source(&row)? != p.channel.as_ref().map(|c| &c.origin)
        || row.active_turn.as_ref().map(|t| &t.turn_id) != chat.turn_id.as_ref()
        || row.credential_api_key_id != chat.api_key_id
        || row.agent_id.as_ref() != Some(&chat.agent_id)
        || row.role != chat.role
        || row.group_id != chat.execution_group_id
    {
        return Err(unavailable());
    }
    if let Some(group) = &row.group_id {
        let group = assistant_group_task::group_in_session(db, &row.user_id, group, tx).await?;
        if !group.member_agent_ids.contains(&chat.agent_id) {
            return Err(unavailable());
        }
    }
    let owner = row.agent_owner_id.as_deref().unwrap_or(&chat.user_id);
    let agent = db
        .collection::<AssistantAgent>(AGENTS)
        .find_one(doc! {"_id":&chat.agent_id,"user_id":owner,"destroyed_at":null})
        .session(&mut *tx)
        .await?
        .ok_or_else(unavailable)?;
    if agent.is_nyxbot() != chat.is_orchestrator() {
        return Err(unavailable());
    }
    let triggers = db.collection::<Trigger>(TRIGGERS);
    // Exact IDs already name a single target. A replay of "latest" must
    // never cancel or move a different reminder.
    if p.latest {
        bind_input(db, &row, p, tx).await?;
    }
    let mut filter = target_filter(chat, p.channel.as_ref());
    filter.insert("_id", &p.id);
    let existing = triggers.find_one(filter.clone()).session(&mut *tx).await?;
    if matches!(p.change, Change::Cancel) {
        let current = existing.ok_or_else(unavailable)?;
        trigger_service::delete_in_session(db, &current, tx).await?;
        return Ok(Some("trigger_deleted"));
    }
    let due = p.due.as_ref().ok_or_else(unavailable)?;
    let at = due.local.to_utc();
    check_time(at)?;
    let spec = schedule(at);
    let now = Utc::now();
    let (trigger, event) = match &p.change {
        Change::Create(text) => {
            if let Some(t) = existing {
                if t.schedule.as_ref() == Some(&spec)
                    && t.reminder.as_ref().is_some_and(|r| &r.text == text)
                {
                    return Ok(None);
                }
                return Err(invalid("This reminder has since changed"));
            }
            // The durable input survives cancellation and prevents replaying
            // the original call from recreating a deleted reminder.
            bind_input(db, &row, p, tx).await?;
            trigger_service::reserve_schedule(db, &row.user_id, tx).await?;
            let trigger = Trigger {
                id: p.id.clone(),
                user_id: row.user_id.clone(),
                label: "Reminder".into(),
                source: TriggerSource::Schedule,
                verification: TriggerVerification::Schedule,
                secret_hash: format!("schedule:{}", p.id),
                status: TriggerStatus::Active,
                schedule: Some(spec),
                schedule_state: ScheduleState {
                    next_due_at: Some(at),
                    ..Default::default()
                },
                reminder: Some(Box::new(Reminder {
                    thread_id: row.id.clone(),
                    agent_id: agent.id.clone(),
                    group_id: row.group_id.clone(),
                    text: text.clone(),
                    channel: p.channel.clone(),
                    member_use: row.member_use,
                })),
                assistant_target_owner: Some(AssistantTargetOwner {
                    agent_id: agent.id,
                    owner_id: owner.into(),
                    eligibility_revision: row.member_use.eligibility_revision,
                }),
                delivery: TriggerDelivery::Assistant {
                    agent_id: String::new(),
                    instruction: String::new(),
                    thread_policy: None,
                    deliver_to: DeliverTo::Thread,
                    confirmation_policy: Default::default(),
                },
                user_service_id: None,
                setup_watch_id: None,
                overlap: Default::default(),
                delivery_secret_encrypted: None,
                delivery_key_id: None,
                verification_secret_encrypted: None,
                secret_context_versions: Default::default(),
                created_at: now,
                updated_at: now,
            };
            triggers.insert_one(&trigger).session(&mut *tx).await?;
            (trigger, "trigger_created")
        }
        Change::Move => {
            let stored = existing.ok_or_else(unavailable)?;
            let next = triggers
                .find_one_and_update(
                    filter,
                    doc! {"$set":{
                        "schedule.at":date(at),"schedule_state.next_due_at":date(at),
                        "updated_at":date(now.max(stored.updated_at+Duration::milliseconds(1)))
                    }},
                )
                .return_document(ReturnDocument::After)
                .session(&mut *tx)
                .await?
                .ok_or_else(unavailable)?;
            (next, "trigger_updated")
        }
        Change::Cancel => unreachable!(),
    };
    if let Some(zone) = due.initialize {
        settings::initialize_timezone(db, &row.user_id, zone, Some(&mut *tx)).await?;
    }
    set_schedule_job(db, &trigger, tx).await?;
    Ok(Some(event))
}

/// A reminder has exactly one possible occurrence, including across edits by
/// an older management replica and attempts to run a schedule manually.
pub fn valid_run(trigger: &Trigger, run: &TriggerRun) -> bool {
    let Some(r) = &trigger.reminder else {
        return false;
    };
    let Some(spec) = &trigger.schedule else {
        return false;
    };
    matches!(trigger.delivery, TriggerDelivery::Assistant { .. })
        && run.trigger_id == trigger.id
        && run.user_id == trigger.user_id
        && run.configured_agent_id.as_ref() == Some(&r.agent_id)
        && trigger.source == TriggerSource::Schedule
        && trigger.schedule_state.occurrences == 1
        && *spec == schedule(run.scheduled_at)
        && run.id == run_id(&trigger.id, run.scheduled_at)
        && r.member_use == run.member_use
        && trigger
            .assistant_target_owner
            .as_ref()
            .is_some_and(|a| a.agent_id == r.agent_id)
}

pub async fn admit(
    db: &Database,
    job: &Document,
    run: &TriggerRun,
    trigger: &Trigger,
    agent: &AssistantAgent,
) -> AppResult<TriggerRun> {
    let r = trigger
        .reminder
        .as_ref()
        .filter(|_| valid_run(trigger, run))
        .ok_or_else(unavailable)?;
    let claim = TurnClaim {
        enroll_v2: false,
        trigger_updated_at: trigger.updated_at,
        continuation: false,
        run_id: run.id.clone(),
        fence: job.get_str("fence").unwrap_or_default().to_owned(),
    };
    transaction_service::run_db_only(
        db,
        &(db, run, r, agent, claim),
        |tx, (db, run, r, agent, claim)| Box::pin(admit_in_session(db, run, r, agent, claim, tx)),
    )
    .await
}

async fn admit_in_session(
    db: &Database,
    run: &TriggerRun,
    r: &Reminder,
    agent: &AssistantAgent,
    claim: &TurnClaim,
    tx: &mut ClientSession,
) -> AppResult<TriggerRun> {
    let owner = &run.user_id;
    if let Some(org) = run.org_specialist_owner_id.as_deref() {
        if agent.user_id != org
            || !org_agent_service::use_revision_is_live(
                db,
                tx,
                owner,
                org,
                &r.agent_id,
                r.member_use,
            )
            .await?
        {
            return Err(unavailable());
        }
    } else if db
        .collection::<Document>(AGENTS)
        .update_one(
            doc! {"_id":&r.agent_id,"user_id":owner,"destroyed_at":null},
            doc! {"$inc":{"reminder_fence":1_i64}},
        )
        .session(&mut *tx)
        .await?
        .matched_count
        != 1
    {
        return Err(unavailable());
    }
    if let Some(c) = &r.channel
        && c.origin.org_execution.is_some()
    {
        Box::pin(org_channel_service::validate_in_session(
            db,
            tx,
            &c.origin,
            owner,
            &r.agent_id,
            true,
        ))
        .await?;
    }
    admit_turn(db, owner, claim, &r.thread_id, &run.id, r.member_use, tx).await?;
    let now = Utc::now();
    let row = db
        .collection::<AssistantConversation>(THREADS)
        .find_one_and_update(
            doc! {"_id":&r.thread_id,"user_id":owner,"agent_id":&r.agent_id,"group_id":&r.group_id,
            "collaboration":null,"shared_agent_thread":{"$ne":true},"guild_run_id":null},
            doc! {"$inc":{"message_count":1_i64},"$set":{"updated_at":date(now)}},
        )
        .return_document(ReturnDocument::After)
        .session(&mut *tx)
        .await?
        .ok_or_else(unavailable)?;
    if row.agent_owner_id.as_deref().unwrap_or(owner) != agent.user_id
        || row.member_use != r.member_use
    {
        return Err(unavailable());
    }
    if let Some(group_id) = &r.group_id {
        let group = assistant_group_task::group_in_session(db, owner, group_id, tx).await?;
        if !group.member_agent_ids.contains(&r.agent_id) {
            return Err(unavailable());
        }
        assistant_group_task::post_in_session(
            db,
            owner,
            group_id,
            &run.id,
            Some(agent),
            &r.text,
            vec![],
            tx,
        )
        .await?;
    }
    db.collection::<Document>(MESSAGES)
        .insert_one(doc! {
            "_id": &run.id, "turn_id": &run.id,"conversation_id":&row.id,"user_id":owner,
            "seq":row.message_count, "role":"assistant","status":"completed","origin":"trigger",
            "text":&r.text,"created_at":date(now)
        })
        .session(&mut *tx)
        .await?;
    db.collection::<TriggerRun>(RUNS)
        .find_one(doc! {"_id":&run.id})
        .session(tx)
        .await?
        .ok_or_else(unavailable)
}
