use super::*;
use crate::models::{
    channel_bot::ChannelBot, channel_message::ChannelMessage, nyxbot_channel::NyxbotEvent,
};
use crate::services::channel_guest_access as guest;

/// Returns live policy after taking the same fence as stop/settings/allocation.
/// Queued work ignores subscription expiry only, never sender or agent changes.
pub async fn validate_in_session(
    db: &Database,
    owner: &str,
    origin: &ChannelOrigin,
    conversation: &str,
    admitted: bool,
    session: &mut ClientSession,
) -> AppResult<NyxbotThread> {
    Box::pin(validate_bound(
        db,
        owner,
        origin,
        conversation,
        admitted,
        None,
        session,
    ))
    .await
}

async fn validate_bound(
    db: &Database,
    owner: &str,
    origin: &ChannelOrigin,
    conversation: &str,
    admitted: bool,
    pending_guest: Option<&guest::GuestTurn>,
    session: &mut ClientSession,
) -> AppResult<NyxbotThread> {
    let b = origin.thread.as_deref().ok_or_else(not_found)?;
    let channel_access = if let Some(e) = &origin.org_execution {
        Some(
            Box::pin(super::super::org_channel_service::validate_in_session(
                db,
                session,
                origin,
                owner,
                &e.agent_id,
                true,
            ))
            .await?,
        )
    } else {
        None
    };
    let transport_owner = channel_access
        .as_ref()
        .map_or(owner, |a| a.channel().user_id.as_str());
    let mut channel = fence(db, &origin.nyxbot_channel_id, transport_owner, session).await?;
    if let Some(access) = &channel_access {
        if access.execution().guest != b.guest {
            return Err(not_found());
        }
        channel.owner_sender_ids = if b.guest {
            Vec::new()
        } else {
            vec![b.sender_id.clone()]
        };
    }
    let owner = transport_owner;
    if channel.status != "active"
        || !super::super::channel_thread_service::gateway::supports(&channel)
    {
        return Err(not_found());
    }
    if let Some(org) = &channel.bot_owner_id
        && !super::super::org_service::is_admin(db, owner, org).await?
    {
        return Err(not_found());
    }
    let mut child_filter = doc! {"_id":&b.child_id,"user_id":owner,"channel_id":&channel.id,"partition":&origin.partition,"record_scope":SCOPE};
    let hosted = guest::is_hosted_conversation(conversation);
    if channel_access.is_none() {
        if !hosted {
            child_filter.insert("conversation_id", conversation);
        }
    } else if !hosted {
        let e = origin.org_execution.as_ref().ok_or_else(not_found)?;
        if db.collection::<bson::Document>(crate::models::org_channel::LANES).find_one(doc!{"conversation_id":conversation,
            "channel_id":&channel.id,"partition":&origin.partition,"actor_id":&e.actor_id,"agent_id":&e.agent_id,
            "binding_revision":&e.revision,"guest_revision":&e.guest_revision}).session(&mut *session).await?.is_none() {return Err(not_found());}
    }
    let child = db
        .collection::<NyxbotThread>(THREADS)
        .find_one(child_filter)
        .session(&mut *session)
        .await?
        .ok_or_else(not_found)?;
    if !supported_child(&child) {
        return Err(not_found());
    }
    let settings = db
        .collection::<NyxbotThread>(THREADS)
        .find_one(doc! {"_id":&child.follow.settings_chat_id,
        "user_id":owner,"channel_id":&channel.id,"record_scope":{"$ne":SCOPE}})
        .session(&mut *session)
        .await?
        .ok_or_else(not_found)?;
    if hosted {
        Box::pin(validate_hosted(
            db,
            &channel,
            &child,
            origin,
            conversation,
            pending_guest,
            session,
        ))
        .await?;
    }
    if channel_generation(&channel, &settings) != b.channel_generation {
        return Err(not_found());
    }
    let bot = db
        .collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
        .find_one(doc! {
            "_id":&channel.channel_bot_id,
            "user_id":channel.bot_owner_id.as_deref().unwrap_or(owner),
            "is_active":true,"status":"active"
        })
        .session(&mut *session)
        .await?
        .ok_or_else(not_found)?;
    let source = db
        .collection::<ChannelMessage>(crate::models::channel_message::COLLECTION_NAME)
        .find_one(doc! {
            "_id":&b.source_message_id,"direction":"inbound",
            "channel_bot_id":&bot.id,"user_id":&bot.user_id,
            "platform":&bot.platform,"sender_platform_id":&b.sender_id,
            "agent_api_key_id":&channel.route_api_key_id
        })
        .session(&mut *session)
        .await?
        .ok_or_else(not_found)?;
    let sender_eligibility = match source.thread_context.as_ref() {
        Some(facts) => eligible_for_facts(&channel, &settings, facts, &b.sender_id),
        // Older inbound rows have no facts. Preserve their pre-follow
        // eligibility semantics instead of making the additive facts field a
        // prerequisite for an existing binding.
        None => eligible(&channel, &settings, &b.sender_id),
    };
    if child.follow.binding_generation != b.generation
        || settings.follow.binding_generation != b.generation
        || child.follow.bound_agent_id.as_deref() != Some(&b.agent_id)
        || settings
            .agent_id
            .as_deref()
            .or(channel.agent_id.as_deref())
            .is_some_and(|id| id != b.agent_id)
        || sender_eligibility != Some(b.guest)
    {
        return Err(not_found());
    }
    let on = super::super::feature_flag_service::personal_flag_enabled(
        db,
        owner,
        super::super::feature_flag_service::NYXBOT_THREAD_FOLLOW_FLAG_KEY,
    )
    .await?;
    if !admitted && !b.queued {
        if settings
            .follow
            .threads
            .as_deref()
            .is_some_and(|s| s != "follow")
            || child.follow.follow_revision != b.revision
        {
            return Err(not_found());
        }
        let available = match child.follow.follow_state.as_deref() {
            Some("opening") => child
                .follow
                .follow_opening_expires_at
                .is_some_and(|t| t > Utc::now()),
            Some("active") => follows(&child),
            Some("stopped" | "expired") => settings.reply_mode.as_deref() == Some("all"),
            _ => false,
        };
        if on && !available {
            return Err(not_found());
        }
    }
    if !admitted
        && !b.queued
        && !on
        && settings.reply_mode.as_deref() != Some("all")
        && !source.thread_context.as_ref().is_some_and(|f| {
            matches!(
                f.address,
                crate::models::channel_thread::ThreadAddress::Mention
                    | crate::models::channel_thread::ThreadAddress::ReplyToBot
                    | crate::models::channel_thread::ThreadAddress::MailboxTo
                    | crate::models::channel_thread::ThreadAddress::VerifiedReply
            )
        })
    {
        return Err(not_found());
    }
    if !source.thread_context.as_ref().is_some_and(|f| {
        f.version == 1
            && matches!(
                f.sender_kind,
                ThreadSenderKind::Human | ThreadSenderKind::Bot
            )
            && b.sender_kind.is_none_or(|kind| kind == f.sender_kind)
            && (f.sender_kind != ThreadSenderKind::Bot
                || (b.guest && f.address == crate::models::channel_thread::ThreadAddress::Mention))
            && Some(f.kind) == child.follow.thread_kind
            && f.root_id == child.follow.thread_root_id
            && Some(&f.chat_id) == child.platform_chat_id.as_ref()
    }) {
        return Err(not_found());
    }
    let key = db
        .collection::<bson::Document>("api_keys")
        .find_one(doc! {"_id":&channel.route_api_key_id, "user_id":&bot.user_id,"is_active":true})
        .projection(doc! {"user_id":1,"client_ownership.client_id":1})
        .session(&mut *session)
        .await?
        .ok_or_else(not_found)?;
    if !crate::services::key_service::client_keys::allowed(db, &key, Some(&mut *session)).await? {
        return Err(not_found());
    }
    let agent = db
        .collection::<crate::models::assistant_agent::AssistantAgent>(
            crate::models::assistant_agent::COLLECTION_NAME,
        )
        .find_one(doc! {"_id":&b.agent_id,"user_id":channel.org_specialist.as_ref().map_or(owner, |b| b.org_id.as_str()),"destroyed_at":bson::Bson::Null})
        .session(&mut *session)
        .await?;
    if agent.is_none() {
        return Err(not_found());
    }
    let route = super::super::channel_routing_service::resolve_agent(
        db,
        &bot.id,
        source
            .platform_conversation_id
            .as_deref()
            .ok_or_else(not_found)?,
        Some(&b.sender_id),
        &bot.user_id,
    )
    .await?;
    if !route.is_some_and(|r| {
        r.api_key_id == channel.route_api_key_id && r.conversation.id == source.conversation_id
    }) {
        return Err(not_found());
    }
    // Follow selection projects this same verified agent onto the child.
    let mut child = child;
    child.agent_id = Some(b.agent_id.clone());
    Ok(child)
}

async fn validate_hosted(
    db: &Database,
    channel: &NyxbotChannel,
    child: &NyxbotThread,
    origin: &ChannelOrigin,
    conversation: &str,
    pending_guest: Option<&guest::GuestTurn>,
    session: &mut ClientSession,
) -> AppResult<()> {
    let b = origin.thread.as_deref().ok_or_else(not_found)?;
    let platform = crate::services::channel_platform::canonical_platform(&origin.platform);
    let mut filter = doc! {
        "channel_id": &channel.id,
        "user_id": &channel.user_id,
        "expires_at": {"$gt": bson::DateTime::now()},
    };
    if let Some(turn) = pending_guest {
        filter.insert("_id", &turn.source_event_id);
        filter.insert("turn_id", bson::Bson::Null);
    } else {
        if let Some(id) = &origin.native_event_id {
            filter.insert("_id", id);
        } else {
            filter.insert("event_id", &b.source_message_id);
        }
        filter.insert("conversation_id", conversation);
        filter.insert("turn_id", doc! {"$type":"string"});
    }
    let event = db
        .collection::<NyxbotEvent>(crate::models::nyxbot_channel::EVENTS_COLLECTION_NAME)
        .find_one(filter)
        .session(&mut *session)
        .await?
        .filter(|event| {
            event
                .delivery
                .as_ref()
                .is_some_and(|delivery| delivery.guest && &delivery.origin == origin)
        })
        .ok_or_else(not_found)?;
    let retained;
    let turn = if let Some(turn) = pending_guest {
        turn
    } else {
        retained = guest::admitted_turn(
            db,
            &channel.channel_bot_id,
            &channel.id,
            platform,
            &event.id,
        )
        .await?
        .ok_or_else(not_found)?;
        if let Err(error) = guest::revalidate(db, &retained).await {
            return match error {
                AppError::Forbidden(_) => Err(not_found()),
                error => Err(error),
            };
        }
        &retained
    };
    let assignment = turn.hosted_assignment.as_ref().ok_or_else(not_found)?;
    if !b.guest
        || !turn.matches_sender(&b.sender_id)
        || child
            .conversation_id
            .as_deref()
            .is_none_or(guest::is_hosted_conversation_namespace)
        || turn.hosted_conversation_id() != conversation
        || turn.source_event_id != event.id
        || turn.bot_id != channel.channel_bot_id
        || turn.binding_id != channel.id
        || turn.platform != platform
        || turn.conversation_id
            != guest::transport::destination(
                child
                    .platform_chat_id
                    .as_deref()
                    .unwrap_or(&child.partition),
                child.platform_thread_id.as_deref(),
            )
        || assignment.followed_child_id.as_deref() != Some(child.id.as_str())
        || child.follow.settings_chat_id.as_deref() != Some(assignment.settings_chat_id.as_str())
        || assignment.agent_id != b.agent_id
        || assignment.settings_generation != b.generation
        || assignment.channel_generation != b.channel_generation
        || origin.org_execution.as_ref().is_some_and(|execution| {
            !execution.guest
                || execution.agent_id != assignment.agent_id
                || execution.sender_hash
                    != crate::services::org_channel_service::sender_identity(channel, &b.sender_id)
                || assignment.org_binding_revision.as_deref() != Some(execution.revision.as_str())
        })
    {
        return Err(not_found());
    }
    Ok(())
}

pub(crate) async fn admit_hosted_turn(
    db: &Database,
    owner: &str,
    origin: &ChannelOrigin,
    conversation: &str,
    turn: &guest::GuestTurn,
    session: &mut ClientSession,
) -> AppResult<()> {
    let child = Box::pin(validate_bound(
        db,
        owner,
        origin,
        conversation,
        false,
        Some(turn),
        session,
    ))
    .await?;
    activate(
        db,
        &child,
        origin.thread.as_deref().ok_or_else(not_found)?,
        session,
    )
    .await
}

pub async fn admit_turn(
    db: &Database,
    owner: &str,
    origin: &ChannelOrigin,
    conversation: &str,
    session: &mut ClientSession,
) -> AppResult<()> {
    if origin.thread.is_none() {
        if let Some(e) = &origin.org_execution {
            Box::pin(super::super::org_channel_service::validate_in_session(
                db,
                session,
                origin,
                owner,
                &e.agent_id,
                true,
            ))
            .await?;
        }
        return Ok(());
    }
    let child = validate_in_session(db, owner, origin, conversation, false, session).await?;
    activate(db, &child, origin.thread.as_deref().unwrap(), session).await
}

async fn activate(
    db: &Database,
    child: &NyxbotThread,
    b: &ThreadTurnBinding,
    session: &mut ClientSession,
) -> AppResult<()> {
    let now = Utc::now();
    let mut set = doc! {"last_message_id":&b.source_message_id,"last_message_at":bson::DateTime::from_chrono(now),
    "follow_last_admitted_at":bson::DateTime::from_chrono(now),"updated_at":bson::DateTime::from_chrono(now)};
    if matches!(
        child.follow.follow_state.as_deref(),
        Some("opening" | "active")
    ) && b.sender_kind != Some(ThreadSenderKind::Bot)
        && !b.queued
        && super::super::feature_flag_service::personal_flag_enabled(
            db,
            &child.user_id,
            super::super::feature_flag_service::NYXBOT_THREAD_FOLLOW_FLAG_KEY,
        )
        .await?
    {
        set.insert("follow_state", "active");
        set.insert(
            "follow_expires_at",
            bson::DateTime::from_chrono(now + Duration::hours(IDLE_HOURS)),
        );
        if child.follow.follow_state.as_deref() == Some("opening") {
            set.insert("follow_started_at", bson::DateTime::from_chrono(now));
        }
    }
    db.collection::<NyxbotThread>(THREADS)
        .update_one(doc! {"_id":&child.id}, doc! {"$set":set})
        .session(session)
        .await?;
    Ok(())
}

/// Drop revoked queued authority before constructing any owner event input.
pub async fn filter_events(
    db: &Database,
    owner: &str,
    conversation: &str,
    events: Vec<AgentEvent>,
    session: &mut ClientSession,
) -> AppResult<Vec<AgentEvent>> {
    let mut allowed = Vec::new();
    for mut event in events {
        if event.kind == "skill_publication"
            && event
                .channel_contexts
                .iter()
                .any(|context| context.meta_grant.is_some())
            && !super::super::async_service_operation::meta_lineage::contexts_current(
                db,
                session,
                &event.channel_contexts,
            )
            .await?
        {
            continue;
        }
        if event.kind == "action_denied"
            && event
                .channel_contexts
                .iter()
                .any(|context| context.meta_grant.is_some())
            && !super::super::assistant_acknowledgement_service::source::continuation_current(
                db,
                session,
                owner,
                conversation,
                &event,
            )
            .await?
        {
            continue;
        }
        if !event.source_event_ids.is_empty() {
            let mut sources = Vec::new();
            let mut origins = Vec::new();
            for source in &event.source_event_ids {
                if let Some(origin) = Box::pin(
                    super::super::channel_turn_delivery::queued_origin_in_session(
                        db,
                        owner,
                        conversation,
                        source,
                        session,
                    ),
                )
                .await?
                {
                    sources.push(source.clone());
                    origins.push(origin);
                } else {
                    if event.media_event_ids.contains(source) {
                        use super::super::assistant_channel_media::queue::NoticeReason;
                        let existing = db
                            .collection::<NyxbotEvent>(
                                crate::models::nyxbot_channel::EVENTS_COLLECTION_NAME,
                            )
                            .find_one(
                                doc! {"_id":source,"$or":[{"user_id":owner},{"delivery.origin.org_execution.actor_id":owner}],"conversation_id":conversation},
                            )
                            .session(&mut *session)
                            .await?;
                        let reason =
                            if existing.is_none_or(|source| source.expires_at <= Utc::now()) {
                                NoticeReason::Expired
                            } else {
                                NoticeReason::Revoked
                            };
                        Box::pin(
                            super::super::assistant_channel_media::queue::notice_in_session(
                                db,
                                session,
                                owner,
                                conversation,
                                &event,
                                reason,
                            ),
                        )
                        .await?;
                    }
                    db.collection::<bson::Document>(crate::models::nyxbot_channel::EVENTS_COLLECTION_NAME)
                        .update_one(doc! {"_id": source, "$or":[{"user_id":owner},{"delivery.origin.org_execution.actor_id":owner}],
                            "delivery.state": {"$in": ["waiting", "pending"]}},
                            doc! {"$set": {"status": "refused", "delivery.state": "refused"},
                                "$unset": {
                                    "event_context_ciphertext": "",
                                    "event_context_version": "",
                                    "delivery.target_ciphertext": "",
                                    "delivery.target_context_version": "",
                                }})
                        .session(&mut *session).await?;
                }
            }
            event.media_event_ids.retain(|id| sources.contains(id));
            event
                .channel_contexts
                .retain(|context| sources.contains(&context.source_event_id));
            event.source_event_ids = sources;
            event.reply_to = origins;
            if !event.source_event_ids.is_empty() {
                allowed.push(event);
            }
            continue;
        }
        // Legacy generic message queues have no recoverable original target.
        // Do not turn them into a reply to whichever message arrived last.
        if event.kind == "message" && event.reply_to.iter().any(|o| o.thread.is_none()) {
            continue;
        }
        let mut valid = true;
        for origin in &event.reply_to {
            if origin.thread.is_some() {
                match Box::pin(validate_in_session(
                    db,
                    owner,
                    origin,
                    conversation,
                    true,
                    session,
                ))
                .await
                {
                    Ok(_) => {}
                    Err(AppError::NotFound(_)) => {
                        valid = false;
                        break;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        if valid {
            allowed.push(event);
        }
    }
    Ok(allowed)
}

pub async fn prune_queue(db: &Database, owner: &str, conversation: &str) -> AppResult<usize> {
    let db = db.clone();
    let owner = owner.to_owned();
    let conversation = conversation.to_owned();
    let mut session = db.client().start_session().await?;
    session.start_transaction().and_run2(async move |session| {
            let db=&db;
            let owner=owner.as_str();
            let conversation=conversation.as_str();

        let work:AppResult<usize>=Box::pin(async{
            let rows=db.collection::<AssistantConversation>(crate::models::assistant_conversation::COLLECTION_NAME);
            let Some(row)=rows.find_one(doc! {"_id":conversation,"user_id":owner}).session(&mut *session).await? else{return Ok(0);};
            let events=Box::pin(filter_events(db,owner,conversation,row.pending_events,session)).await?;
            {
                rows.update_one(doc! {"_id":conversation,"user_id":owner},doc! {"$set":{"pending_events":bson::to_bson(&events).map_err(|_|not_found())?}})
                    .session(&mut *session).await?;
            }
            Ok(events.len())
        }).await;
        transactions::transaction_result(work)
    }).await.map_err(transactions::map_transaction_error)
}

/// A short transaction ends before any provider I/O. Every split send repeats
/// this authority check; the reply anchor always remains the admitted source.
pub async fn validate_delivery(
    db: &Database,
    owner: &str,
    origin: &ChannelOrigin,
    conversation: &str,
) -> AppResult<NyxbotThread> {
    validate_delivery_bound(db, owner, origin, conversation, None).await
}

/// A source waiting for model setup has its original delivery and guest
/// authority, but no admitted assistant turn or durable guest work yet.
pub(crate) async fn validate_pending_hosted_delivery(
    db: &Database,
    owner: &str,
    origin: &ChannelOrigin,
    turn: &guest::GuestTurn,
) -> AppResult<NyxbotThread> {
    guest::revalidate(db, turn).await?;
    validate_delivery_bound(
        db,
        owner,
        origin,
        &turn.hosted_conversation_id(),
        Some(turn.clone()),
    )
    .await
}

async fn validate_delivery_bound(
    db: &Database,
    owner: &str,
    origin: &ChannelOrigin,
    conversation: &str,
    pending_guest: Option<guest::GuestTurn>,
) -> AppResult<NyxbotThread> {
    let db = db.clone();
    let owner = owner.to_owned();
    let conversation = conversation.to_owned();
    let origin = origin.clone();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run2(async move |session| {
            let db = &db;
            let owner = owner.as_str();
            let conversation = conversation.as_str();
            let origin = &origin;

            transactions::transaction_result(
                Box::pin(validate_bound(
                    db,
                    owner,
                    origin,
                    conversation,
                    true,
                    pending_guest.as_ref(),
                    session,
                ))
                .await,
            )
        })
        .await
        .map_err(transactions::map_transaction_error)
}

/// Coalesce only inside this child. Its native thread already receives the
/// original answer, so repeats never grow queued/active reply-target arrays.
/// Renewal and duplicate recognition share the stop/admission fence.
pub async fn coalesce(
    db: &Database,
    owner: &str,
    conversation: &str,
    key: &str,
    origin: &ChannelOrigin,
) -> AppResult<Option<bool>> {
    if origin.thread.as_ref().is_none_or(|b| b.guest) {
        return Err(not_found());
    }
    let db = db.clone();
    let owner = owner.to_owned();
    let conversation = conversation.to_owned();
    let key = key.to_owned();
    let origin = origin.clone();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run2(async move |session| {
            let work: AppResult<Option<bool>> = Box::pin(async {
                let child =
                    validate_in_session(&db, &owner, &origin, &conversation, false, session)
                        .await?;
                let row = db
                    .collection::<AssistantConversation>(
                        crate::models::assistant_conversation::COLLECTION_NAME,
                    )
                    .find_one(doc! {"_id": &conversation, "user_id": &owner})
                    .session(&mut *session)
                    .await?
                    .ok_or_else(not_found)?;
                let running =
                    super::super::assistant_nyxagent::live_turn(&row, Utc::now()).filter(|turn| {
                        turn.invocation_id.is_none()
                            && turn.question_key.as_deref() == Some(key.as_str())
                    });
                let queued = row.pending_events.iter().find(|event| {
                    event.invocation_id.is_none()
                        && event.question_key.as_deref() == Some(key.as_str())
                });
                let previous = if let Some(turn) = running {
                    turn.asked_from.as_ref()
                } else if let Some(event) = queued {
                    event.reply_to.first()
                } else {
                    return Ok(None);
                };
                let Some(previous) = previous.filter(|o| o.thread.is_some()) else {
                    return Ok(None);
                };
                match validate_in_session(&db, &owner, previous, &conversation, true, session).await
                {
                    Ok(_) => {}
                    Err(AppError::NotFound(_)) => return Ok(None),
                    Err(error) => return Err(error),
                }
                activate(&db, &child, origin.thread.as_deref().unwrap(), session).await?;
                Ok(Some(running.is_none()))
            })
            .await;
            transactions::transaction_result(work)
        })
        .await
        .map_err(transactions::map_transaction_error)
}
