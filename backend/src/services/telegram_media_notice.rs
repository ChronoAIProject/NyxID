//! A refused callback can answer only the authenticated Telegram message that produced it.
use super::{
    channel_guest_access::{AnswerAudience, transport},
    channel_inbound_service::InboundDeps,
    channel_notices::Notice,
    channel_platform::{
        BotCredentials, InboundMessage, OutboundReply, PlatformAdapter, canonical_platform,
    },
    channel_routing_service::{self as routing, AgentRoute},
    channel_text_delivery as journal,
    channel_turn_delivery::{self, Admission},
    nyxbot_gateway_service as gateway,
};
use crate::{
    errors::{AppError, AppResult},
    models::{
        channel_bot::ChannelBot,
        channel_message::{COLLECTION_NAME as MESSAGES, ChannelMessage},
        channel_text_delivery::TextPartState,
        nyxbot_channel::{
            COLLECTION_NAME as CHANNELS, NoticeLanguage, NyxbotChannel, NyxbotThread,
            THREADS_COLLECTION_NAME as THREADS,
        },
    },
};
use bson::{Document, doc};
use mongodb::{ClientSession, Database};
use serde_json::Value;

pub(super) const READINESS: &str = "channel:telegram-media-refusal-v1";

#[derive(Clone, Copy, serde::Serialize)]
struct Addressing {
    mentioned: bool,
    replied: bool,
}

impl Addressing {
    fn from(inbound: &InboundMessage, bot: &ChannelBot) -> Self {
        let message = &inbound.raw_data["message"];
        let mentions = super::channel_native_mentions::telegram(message, bot);
        let from = &message["reply_to_message"]["from"];
        Self {
            mentioned: mentions.bot && !mentions.invalid,
            replied: from["is_bot"] == true
                && from["id"]
                    .as_i64()
                    .is_some_and(|id| id.to_string() == bot.platform_bot_id),
        }
    }

    fn addressed(self) -> bool {
        self.mentioned || self.replied
    }
}

pub(super) fn source_proof(
    bot: &ChannelBot,
    inbound: &InboundMessage,
    callback: &str,
) -> Option<String> {
    if canonical_platform(&bot.platform) != "telegram" || inbound.attachments.is_empty() {
        return None;
    }
    let native = inbound.raw_data.get("message")?;
    let facts = transport::inbound_facts(bot, inbound, None);
    if facts.sender_id.is_none()
        || !(facts.audience == AnswerAudience::Private || facts.shared_room_verified)
        || super::channel_adapters::telegram::extract_attachments(native)
            .iter()
            .all(|file| file.url.is_empty())
    {
        return None;
    }
    Some(super::mcp_service::canonical_sha256(serde_json::json!([
        callback,
        bot.platform_bot_id,
        bot.ownership_version,
        inbound.conversation_type,
        Addressing::from(inbound, bot),
        super::channel_adapters::telegram::topic_of(native)
    ])))
}

fn scope(platform: &str, bot: &str, chat: &str, message: &str) -> Document {
    doc! {"platform": platform, "channel_bot_id":bot, "platform_conversation_id":chat,
    "platform_message_id":message, "direction":"inbound"}
}

// Ingress and the decision to close this original message both write the live
// owner. No new callback can slip between the final outcome read and closure.
pub(super) async fn closed_in_session(
    db: &Database,
    tx: &mut ClientSession,
    message: &ChannelMessage,
) -> AppResult<bool> {
    let (Some(bot), Some(chat), Some(id)) = (
        &message.channel_bot_id,
        &message.platform_conversation_id,
        &message.platform_message_id,
    ) else {
        return Ok(false);
    };
    let mut filter = scope(&message.platform, bot, chat, id);
    filter.insert("telegram_media_notice_closed", true);
    Ok(db
        .collection::<Document>(MESSAGES)
        .find_one(filter)
        .projection(doc! {"_id":1})
        .session(tx)
        .await?
        .is_some())
}

pub(super) async fn reconcile(
    state: &InboundDeps<'_>,
    bot: &ChannelBot,
    adapter: &dyn PlatformAdapter,
    inbound: &InboundMessage,
) {
    if let Err(error) = Box::pin(attempt(state, bot, adapter, inbound)).await {
        tracing::warn!(bot_id=%bot.id,error_code=error.error_code(),"Telegram media notice did not complete");
    }
}

fn eligible_source(
    bot: &ChannelBot,
    inbound: &InboundMessage,
    route: &AgentRoute,
    ttl: i64,
    proof: &str,
) -> Document {
    let mut eligible = scope(
        &bot.platform,
        &bot.id,
        &inbound.conversation_id,
        &inbound.platform_message_id,
    );
    eligible.extend(doc! {"user_id":&bot.user_id,
        "sender_platform_id":&inbound.sender_platform_id, "thread_id":&inbound.thread_id,
        "conversation_id":&route.conversation.id, "agent_api_key_id":&route.api_key_id,
        "telegram_media_callback":proof,
        "callback_disposition.reason":{"$in":["attachment_unsupported","content_unsupported"]},
        "created_at":{"$gt":bson::DateTime::from_chrono(chrono::Utc::now()-chrono::Duration::seconds(ttl))}});
    eligible
}

async fn close(
    db: &Database,
    bot: &ChannelBot,
    source: &ChannelMessage,
    inbound: &InboundMessage,
) -> AppResult<bool> {
    let mut veto = scope(
        &bot.platform,
        &bot.id,
        &inbound.conversation_id,
        &inbound.platform_message_id,
    );
    veto.insert(
        "$or",
        bson::bson!([
            {"callback_status": {"$ne": "delivered"}},
            {"callback_disposition.status": {"$ne": "refused"}},
            {"telegram_media_notice_closed": true, "_id": {"$ne": &source.id}}
        ]),
    );
    super::transaction_service::run_db_only(
        db,
        &(db, &bot.user_id, &source.id, &veto),
        |tx, &(db, owner, source_id, veto)| {
            Box::pin(async move {
                if !super::channel_admission_service::fence_owner(db, tx, owner).await? {
                    return Ok(false);
                }
                if db
                    .collection::<Document>(MESSAGES)
                    .find_one(veto.clone())
                    .projection(doc! {"_id": 1})
                    .session(&mut *tx)
                    .await?
                    .is_some()
                {
                    return Ok(false);
                }
                Ok(db
                    .collection::<Document>(MESSAGES)
                    .update_one(
                        doc! {"_id": source_id},
                        doc! {"$set": {"telegram_media_notice_closed": true}},
                    )
                    .session(tx)
                    .await?
                    .matched_count
                    == 1)
            })
        },
    )
    .await
}

async fn attempt(
    state: &InboundDeps<'_>,
    original_bot: &ChannelBot,
    adapter: &dyn PlatformAdapter,
    inbound: &InboundMessage,
) -> AppResult<()> {
    let db = &super::transaction_service::durable_database(state.db);
    // The last callback to settle can belong to a different route. Use the
    // current route's original refusal, regardless of which callback woke us.
    let Some(route) = routing::resolve_agent(
        db,
        &original_bot.id,
        &inbound.conversation_id,
        Some(&inbound.sender_platform_id),
        &original_bot.user_id,
    )
    .await?
    else {
        return Ok(());
    };

    let Some((_, gateway_id)) = route.callback_url.rsplit_once("/callbacks/") else {
        return Ok(());
    };
    if !super::nyxbot_gateway_host_move::valid_callback_id(gateway_id) {
        return Ok(());
    }
    let service = super::assistant_service::resolve_admin_service_by_slug(db, "cmaeg").await?;
    let base = gateway::validated_base(&service.base_url)?;
    if route.callback_url != format!("{base}/callbacks/{gateway_id}") {
        return Ok(());
    }

    // An older ingress replica can still admit another callback after closure.
    super::security_readiness_service::require_serving(db, READINESS).await?;
    let Some(proof) = source_proof(original_bot, inbound, &route.callback_url) else {
        return Ok(());
    };
    let eligible = eligible_source(
        original_bot,
        inbound,
        &route,
        state.config.jwt_relay_reply_ttl_secs,
        &proof,
    );
    let Some(source) = db
        .collection::<ChannelMessage>(MESSAGES)
        .find_one(eligible)
        .sort(doc! {"telegram_media_notice_closed": -1, "_id": 1})
        .await?
    else {
        return Ok(());
    };
    let key = format!(
        "telegram-media-refusal:v1:{}:{}:{}",
        original_bot.id, inbound.conversation_id, inbound.platform_message_id
    );
    if let Some(plan) = journal::load(db, &key).await?
        && (plan.source_id != source.id
            || plan
                .parts
                .first()
                .is_none_or(|part| part.state != TextPartState::Pending)
            || plan.retry_at.is_some_and(|at| at > chrono::Utc::now()))
    {
        return Ok(());
    }

    let channel = db
        .collection::<NyxbotChannel>(CHANNELS)
        .find_one(doc! {
            "channel_bot_id":&original_bot.id,"route_api_key_id":&route.api_key_id
        })
        .await?;
    let owner = channel
        .as_ref()
        .map_or(&original_bot.user_id, |c| &c.user_id);
    let creator = gateway::creator_bearer_with(state.jwt_keys, state.config, owner)?;
    let response = gateway::gateway_call_at_base(
        &base,
        reqwest::Method::GET,
        &format!("/channels/{gateway_id}"),
        &creator,
        None,
        None,
    )
    .await?;
    let bot = super::channel_bot_service::get_bot(db, &original_bot.id).await?;
    if !bot.is_active
        || bot.status != "active"
        || bot.ownership_version != original_bot.ownership_version
        || bot.user_id != original_bot.user_id
        || bot.platform_bot_id != original_bot.platform_bot_id
        || bot.platform != original_bot.platform
    {
        return Ok(());
    }
    if response.status != 200
        || !permits(
            &response.body,
            gateway_id,
            owner,
            state.config,
            &route,
            inbound,
            &bot,
        )
    {
        return Ok(());
    }

    let Some(current) = routing::resolve_agent(
        db,
        &bot.id,
        &inbound.conversation_id,
        Some(&inbound.sender_platform_id),
        &bot.user_id,
    )
    .await?
    else {
        return Ok(());
    };
    if current.conversation.id != route.conversation.id
        || current.api_key_id != route.api_key_id
        || current.callback_url != route.callback_url
        || current.conversation.platform != bot.platform
    {
        return Ok(());
    }
    let language = if let Some(prior) = &channel {
        let Some(binding) = response.body["provider"]["binding_id"]
            .as_str()
            .filter(|id| !id.is_empty())
        else {
            return Ok(());
        };
        if response.body["provider"]["slug"] != "nyxbot" {
            return Ok(());
        }
        let binding_filter = doc! {
            "_id": &prior.id, "user_id": owner, "status": "active", "platform": &bot.platform,
            "transport": "gateway", "gateway_source": null, "channel_bot_id": &bot.id,
            "route_id": &route.conversation.id, "route_api_key_id": &route.api_key_id,
            "gateway_channel_id": gateway_id, "binding_id": binding,
        };
        let Some(current) = db
            .collection::<NyxbotChannel>(CHANNELS)
            .find_one(binding_filter)
            .await?
        else {
            return Ok(());
        };
        let Some(language) = chat_permission(
            db,
            &bot,
            current,
            inbound,
            Addressing::from(inbound, &bot).addressed(),
        )
        .await?
        else {
            return Ok(());
        };
        Some(language)
    } else {
        // A NyxBot gateway binding that was retired cannot become an ordinary relay.
        if response.body["provider"]["slug"] == "nyxbot" {
            return Ok(());
        }
        None
    };
    super::ownership_transfer_service::require_current_bot(db, &bot).await?;
    super::channel_guest_access::relay::revalidate_delivery(
        db,
        &source,
        &current.conversation,
        &bot,
        &current.api_key_id,
        None,
    )
    .await?;
    let topic = super::channel_adapters::telegram::topic_of(&inbound.raw_data["message"]);
    let mut reply = OutboundReply {
        text: Some(Notice::AttachmentUnsupported.text(language).into()),
        attachments: Vec::new(),
        reply_to_platform_message_id: source.platform_message_id.clone(),
        metadata: None,
    };
    adapter.reply_context(topic.as_deref(), source.created_at, &mut reply.metadata);
    let credentials =
        super::channel_credentials::resolve_bot_token(db, state.encryption_keys, adapter, &bot)
            .await?;
    if !close(db, &bot, &source, inbound).await? {
        return Ok(());
    }
    let fingerprint = super::channel_reply_plan::fingerprint(std::slice::from_ref(&reply));
    let plan = journal::begin_bound(db, &key, &bot, &source.id, &fingerprint, 1).await?;
    let journal::PartClaim::Send(attempt) = journal::claim(db, &plan, 0).await? else {
        return Ok(());
    };
    match adapter
        .send_reply(
            state.http_client,
            &BotCredentials::from(credentials.as_str()),
            &inbound.conversation_id,
            &reply,
        )
        .await
    {
        Ok(Some(id)) => {
            journal::finish(db, &plan, 0, &attempt, TextPartState::Sent, Some(&id), None).await
        }
        Err(AppError::RateLimitedWithRetry { retry_after }) => {
            journal::defer(db, &plan, 0, &attempt, retry_after).await
        }
        Err(AppError::ChannelConversationNotReachable(_)) => {
            journal::finish(db, &plan, 0, &attempt, TextPartState::Refused, None, None).await
        }
        Err(AppError::ChannelPlatformError(reason))
            if reason == super::telegram_formatting::REJECTED =>
        {
            journal::finish(db, &plan, 0, &attempt, TextPartState::Refused, None, None).await
        }
        _ => Err(journal::unconfirmed()),
    }
}

fn identity(policy: &Value, id: &str) -> bool {
    policy["type"] == "open"
        || (policy["type"] == "allowlist"
            && policy["ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|v| v == id)))
}

fn permits(
    body: &Value,
    id: &str,
    owner: &str,
    config: &crate::config::AppConfig,
    route: &AgentRoute,
    inbound: &InboundMessage,
    bot: &ChannelBot,
) -> bool {
    let def = &body["definition"];
    if body["channel_id"] != id
        || def["owner"]["kind"] != "human"
        || def["owner"]["subject"] != owner
        || def["reply"]["auto_final"] != true
        || !def["reply"]["sinks"]
            .as_array()
            .is_some_and(|sinks| sinks.iter().any(|s| s["type"] == "source"))
    {
        return false;
    }
    let Some(sources) = def["sources"].as_array() else {
        return false;
    };
    let mut matched = sources.iter().filter(|s| {
        s["type"] == "nyxid_relay"
            && s["platform"] == "telegram"
            && s["issuer"]
                .as_str()
                .is_some_and(|value| config.accepts_jwt_issuer(value))
            && s["key_id"] == route.api_key_id.as_str()
            && s["route_ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == &route.conversation.id))
    });
    let Some(source) = matched.next() else {
        return false;
    };
    if matched.next().is_some()
        || !matches!(
            &source["trust_normalized"],
            Value::Null | Value::Bool(false)
        )
        || source["bot_id"]
            .as_str()
            .is_some_and(|id| id != bot.platform_bot_id)
        || source["bot_username"]
            .as_str()
            .is_some_and(|name| !bot.platform_bot_username.eq_ignore_ascii_case(name))
    {
        return false;
    }
    let addressing = Addressing::from(inbound, bot);
    let admission = &source["admission"];
    match admission["type"].as_str() {
        Some("all") => true,
        Some("allowlist") => admission["sender_ids"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id == &inbound.sender_platform_id)),
        Some("scoped") => {
            identity(&admission["senders"], &inbound.sender_platform_id)
                && identity(&admission["chats"], &inbound.conversation_id)
                && (inbound.conversation_type == "private"
                    || admission["groups"] == "all"
                    || match admission["groups"].as_str() {
                        Some("mention") => addressing.mentioned,
                        Some("reply_to_bot") => addressing.replied,
                        Some("mention_or_reply_to_bot") => addressing.addressed(),
                        _ => false,
                    })
        }
        _ => false,
    }
}

/// Apply the same private, member and addressing rules as inbound turns. The
/// first message in a chat uses the ordinary defaults without creating a chat.
async fn chat_permission(
    db: &Database,
    bot: &ChannelBot,
    mut channel: NyxbotChannel,
    inbound: &InboundMessage,
    addressed: bool,
) -> AppResult<Option<NoticeLanguage>> {
    let owner = doc! {"_id": &channel.user_id, "is_active": true, "platform_personal_deleting": {"$ne": true}};
    if channel.bot_owner_id.as_ref().unwrap_or(&channel.user_id) != &bot.user_id
        || db
            .collection::<Document>(crate::models::user::COLLECTION_NAME)
            .find_one(owner)
            .projection(doc! {"_id": 1})
            .await?
            .is_none()
    {
        return Ok(None);
    }
    if let Some(org) = &channel.bot_owner_id
        && !super::org_service::is_admin(db, &channel.user_id, org).await?
    {
        return Ok(None);
    }
    if super::org_channel_service::transport_access(db, &channel).await?
        != super::org_channel_service::OrgAccess::Holds
    {
        return Ok(None);
    }
    super::assistant_nyxagent::require_enabled(db, &channel.user_id).await?;
    let private = inbound.conversation_type == "private";
    let chat = db.collection::<NyxbotThread>(THREADS).find_one(doc!{
        "channel_id":&channel.id,"user_id":&channel.user_id,"platform_chat_id":&inbound.conversation_id,
        "kind":if private {"private"} else {"group"},"platform_thread_id":&inbound.thread_id,
        "record_scope":{"$ne":super::channel_thread_follow_service::SCOPE},
    }).await?;
    if chat
        .as_ref()
        .and_then(|c| c.listen_only)
        .or(channel.listen_only)
        .unwrap_or(false)
    {
        return Ok(None);
    }
    let sender = &inbound.sender_platform_id;
    if channel.org_specialist.is_some() {
        let Some(agent) = chat
            .as_ref()
            .and_then(|c| c.agent_id.as_deref())
            .or(channel.agent_id.as_deref())
        else {
            return Ok(None);
        };
        let (actor, _) =
            super::org_channel_service::sender(db, &channel, sender, true, agent).await?;
        channel.owner_sender_ids = if actor.guest {
            Vec::new()
        } else {
            vec![sender.clone()]
        };
    }
    let admission = channel_turn_delivery::chat_admission(
        &channel,
        Some(&inbound.conversation_type),
        chat.as_ref(),
        sender,
        Some(addressed),
    );
    match admission {
        Admission::Guest => {
            use super::channel_guest_access::{self as guest, VerifiedGuestInput};
            let mode = guest::select_mode_for_bot(db, bot).await?;
            let facts = transport::inbound_facts(bot, inbound, None);
            guest::classify_with_meta(
                db,
                mode,
                VerifiedGuestInput {
                    bot_id: &bot.id,
                    binding_id: &channel.id,
                    platform: "telegram",
                    conversation_id: &transport::destination(
                        &inbound.conversation_id,
                        inbound.thread_id.as_deref(),
                    ),
                    source_event_id: &inbound.platform_message_id,
                    sender_id: facts.sender_id,
                    audience: facts.audience,
                    shared_room_verified: facts.shared_room_verified,
                    meta_grant_id: None,
                },
                None,
            )
            .await?;
        }
        Admission::Owner => {}
        _ => return Ok(None),
    }
    Ok(Some(
        chat.and_then(|c| c.notice_language).unwrap_or_default(),
    ))
}
