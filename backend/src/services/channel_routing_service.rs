//! Conversation-to-agent routing service.
//!
//! Resolves which agent (API key with callback URL) should receive an inbound
//! message based on the conversation, sender, or bot default. Also provides
//! CRUD for conversation routing rules.

use chrono::Utc;
use futures::TryStreamExt;
use mongodb::bson::{self, doc};

use crate::errors::{AppError, AppResult};
use crate::models::api_key::{ApiKey, COLLECTION_NAME as API_KEYS};
use crate::models::channel_conversation::{COLLECTION_NAME, ChannelConversation};

pub(crate) const TELEGRAM_OUTSIDE_SOURCE: &str = "telegram_group_route_outside_source";

/// The create API historically defaulted an omitted chat type to "private".
/// Telegram group and supergroup chat IDs are negative.
fn exact_telegram_group(route: &ChannelConversation) -> bool {
    route.is_active
        && super::channel_platform::canonical_platform(&route.platform) == "telegram"
        && !matches!(route.platform_conversation_id.as_str(), "" | "*")
        && (matches!(
            route.platform_conversation_type.as_str(),
            "group" | "supergroup"
        ) || (route.platform_conversation_type == "private"
            && route
                .platform_conversation_id
                .parse::<i64>()
                .is_ok_and(|id| id < 0)))
}

/// Project source restrictions for one owner's management response. Looking up
/// the active bindings together also covers routes created before a bot linked.
pub(crate) async fn telegram_route_warnings<'a>(
    db: &mongodb::Database,
    owner: &str,
    routes: &'a [ChannelConversation],
) -> std::collections::HashMap<&'a str, &'static str> {
    use std::collections::{HashMap, HashSet};
    #[derive(serde::Deserialize)]
    struct Source {
        channel_bot_id: String,
        route_id: String,
        route_api_key_id: String,
    }
    let candidates: Vec<_> = routes.iter().filter(|r| exact_telegram_group(r)).collect();
    let bots: HashSet<_> = candidates
        .iter()
        .filter_map(|r| r.channel_bot_id.as_deref())
        .collect();
    if bots.is_empty() {
        return HashMap::new();
    }
    let mut filter = telegram_gateway_source_filter(owner);
    filter.insert("channel_bot_id", doc! {"$in": Vec::from_iter(bots)});
    let sources = async {
        db.collection::<Source>(crate::models::nyxbot_channel::COLLECTION_NAME)
            .find(filter)
            .projection(doc! {"_id":0, "channel_bot_id":1, "route_id":1, "route_api_key_id":1})
            .await?
            .try_collect::<Vec<_>>()
            .await
    }
    .await;
    let Ok(sources) = sources else {
        // POST/PUT may already have committed. Report an unknown status without
        // turning a completed mutation into a retryable failure.
        return candidates
            .into_iter()
            .map(|r| (r.id.as_str(), "route_check_unavailable"))
            .collect();
    };
    let registered: HashMap<_, _> = sources
        .iter()
        .map(|s| {
            (
                (s.channel_bot_id.as_str(), s.route_api_key_id.as_str()),
                s.route_id.as_str(),
            )
        })
        .collect();
    candidates
        .into_iter()
        .filter_map(|r| {
            let source =
                registered.get(&(r.channel_bot_id.as_deref()?, r.agent_api_key_id.as_str()))?;
            (*source != r.id).then_some((r.id.as_str(), TELEGRAM_OUTSIDE_SOURCE))
        })
        .collect()
}

pub(super) fn telegram_gateway_source_filter(owner: &str) -> bson::Document {
    doc! {"transport":"gateway", "gateway_source":null, "route_id":{"$type":"string"},
    "status":"active", "platform":"telegram", "$or":[{"bot_owner_id":owner},
        {"bot_owner_id":null,"user_id":owner}]}
}

/// A resolved routing target: the conversation, the callback URL, and the
/// API key ID to sign callbacks with.
#[derive(Debug, Clone)]
pub struct AgentRoute {
    pub conversation: ChannelConversation,
    pub callback_url: String,
    pub api_key_id: String,
}

/// Resolve which agent should handle a message for the given bot + conversation.
///
/// Resolution order:
/// 1. Exact conversation match (`channel_bot_id` + `platform_conversation_id`)
/// 2. Sender-specific match in group contexts (`channel_bot_id` + `platform_sender_id`)
/// 3. Default agent for the bot (`channel_bot_id` + `default_agent: true`)
///
/// Returns `None` if no route is found or the matched API key lacks a callback URL.
pub async fn resolve_agent(
    db: &mongodb::Database,
    channel_bot_id: &str,
    platform_conversation_id: &str,
    platform_sender_id: Option<&str>,
    owner_id: &str,
) -> AppResult<Option<AgentRoute>> {
    if !super::platform_bot_authority::permits_personal_routes(db, channel_bot_id).await? {
        return Ok(None);
    }
    let col = db.collection::<ChannelConversation>(COLLECTION_NAME);

    // Step 1: sender-specific match first (highest priority -- per-user routing in groups)
    let conversation = match platform_sender_id {
        Some(sender_id) if !sender_id.is_empty() => {
            col.find_one(doc! {
                "channel_bot_id": channel_bot_id,
                "user_id": owner_id,
                "platform_conversation_id": platform_conversation_id,
                "platform_sender_id": sender_id,
                "is_active": true,
                "retired_by_transfer": { "$ne": true },
            })
            .await?
        }
        _ => None,
    };

    // Step 2: exact conversation match (no sender filter)
    let conversation = match conversation {
        Some(c) => Some(c),
        None => {
            col.find_one(doc! {
                "channel_bot_id": channel_bot_id,
                "user_id": owner_id,
                "platform_conversation_id": platform_conversation_id,
                "platform_sender_id": null,
                "is_active": true,
                "retired_by_transfer": { "$ne": true },
            })
            .await?
        }
    };

    // Step 3: default agent for the bot
    let conversation = match conversation {
        Some(c) => Some(c),
        None => {
            col.find_one(doc! {
                "channel_bot_id": channel_bot_id,
                "user_id": owner_id,
                "default_agent": true,
                "is_active": true,
                "retired_by_transfer": { "$ne": true },
            })
            .await?
        }
    };

    let conversation = match conversation {
        Some(c) => c,
        None => return Ok(None),
    };

    // Look up the API key to get the callback URL
    let api_key = db
        .collection::<ApiKey>(API_KEYS)
        .find_one(doc! {
            "_id": &conversation.agent_api_key_id,
            "user_id": owner_id,
            "is_active": true,
        })
        .await?;

    if let Some(key) = &api_key
        && !crate::services::key_service::client_keys::allowed(db, key, None).await?
    {
        return Ok(None);
    }
    let callback_url = match api_key
        .filter(|key| ensure_route_agent(key, owner_id).is_ok())
        .and_then(|k| k.callback_url)
    {
        Some(url) if !url.is_empty() => url,
        _ => return Ok(None),
    };

    Ok(Some(AgentRoute {
        api_key_id: conversation.agent_api_key_id.clone(),
        conversation,
        callback_url,
    }))
}

pub fn ensure_route_agent(key: &ApiKey, owner_id: &str) -> AppResult<()> {
    if key.user_id != owner_id {
        return Err(AppError::ValidationError(
            "Agent key and conversation must have the same owner".into(),
        ));
    }
    if !key.is_active || key.expires_at.is_some_and(|expiry| expiry <= Utc::now()) {
        return Err(AppError::ValidationError(
            "Agent key is inactive or expired".into(),
        ));
    }
    if key.platform.as_deref()
        == Some(super::assistant_agent_credential_service::ASSISTANT_PLATFORM)
    {
        return Err(AppError::ValidationError(
            "Assistant chat keys cannot be used as channel route agents".into(),
        ));
    }
    if key
        .callback_url
        .as_deref()
        .is_none_or(|url| url.trim().is_empty())
    {
        return Err(AppError::ValidationError(
            "API key must have a callback_url configured".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn load_callback_key(
    db: &mongodb::Database,
    route: &AgentRoute,
    owner_id: &str,
) -> AppResult<ApiKey> {
    Ok(load_retained_callback_key(db, route, owner_id).await?.key)
}

pub(crate) async fn load_retained_callback_key(
    db: &mongodb::Database,
    route: &AgentRoute,
    owner_id: &str,
) -> AppResult<super::channel_guest_access::relay::RetainedRelayKey> {
    if let Some(bot_id) = route.conversation.channel_bot_id.as_deref() {
        super::platform_bot_authority::require_personal_routes(db, bot_id).await?;
    }
    let key = db
        .collection::<super::channel_guest_access::relay::RetainedRelayKey>(API_KEYS)
        .find_one(doc! { "_id": &route.api_key_id })
        .await?
        .ok_or_else(|| AppError::NotFound("Route agent key is unavailable".into()))?;
    super::key_service::client_keys::require_current(db, &key.key).await?;
    ensure_route_agent(&key.key, owner_id)?;
    if route.conversation.user_id != owner_id
        || key.key.callback_url.as_deref() != Some(route.callback_url.as_str())
    {
        return Err(AppError::Conflict(
            "Route agent callback or owner changed before dispatch".into(),
        ));
    }
    Ok(key)
}

/// Create a new conversation routing rule.
///
/// `channel_bot_id` is `None` for device channels (platform="device"); the
/// caller is responsible for enforcing the `platform == "device" ⇔ bot_id is
/// None` invariant — see `handlers::channel_conversations::create_conversation`.
#[allow(clippy::too_many_arguments)]
pub async fn create_conversation(
    db: &mongodb::Database,
    user_id: &str,
    channel_bot_id: Option<&str>,
    platform: &str,
    platform_conversation_id: &str,
    platform_conversation_type: &str,
    platform_sender_id: Option<&str>,
    agent_api_key_id: &str,
    default_agent: bool,
    allow_agent_initiated: bool,
) -> AppResult<ChannelConversation> {
    create_conversation_with_guest_key(
        db,
        user_id,
        channel_bot_id,
        platform,
        platform_conversation_id,
        platform_conversation_type,
        platform_sender_id,
        agent_api_key_id,
        default_agent,
        allow_agent_initiated,
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn create_conversation_with_guest_key(
    db: &mongodb::Database,
    user_id: &str,
    channel_bot_id: Option<&str>,
    platform: &str,
    platform_conversation_id: &str,
    platform_conversation_type: &str,
    platform_sender_id: Option<&str>,
    agent_api_key_id: &str,
    default_agent: bool,
    allow_agent_initiated: bool,
    dedicate_agent_key: bool,
) -> AppResult<ChannelConversation> {
    if dedicate_agent_key && channel_bot_id.is_none() {
        return Err(AppError::ValidationError(
            "Device routes do not use guest access keys".into(),
        ));
    }
    create_conversation_with_default_policy(
        db,
        user_id,
        channel_bot_id,
        platform,
        platform_conversation_id,
        platform_conversation_type,
        platform_sender_id,
        agent_api_key_id,
        default_agent,
        allow_agent_initiated,
        None,
        dedicate_agent_key,
    )
    .await
}

/// Direct Meta customer setup may claim an unassigned default, but cannot
/// replace an explicit default selected concurrently through ordinary routing.
pub(crate) async fn create_meta_default(
    db: &mongodb::Database,
    owner: &str,
    bot_id: &str,
    platform: &str,
    key: &str,
    callback: &str,
) -> AppResult<ChannelConversation> {
    create_conversation_with_default_policy(
        db,
        owner,
        Some(bot_id),
        platform,
        "*",
        "private",
        None,
        key,
        true,
        false,
        Some(callback),
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn create_conversation_with_default_policy(
    db: &mongodb::Database,
    user_id: &str,
    channel_bot_id: Option<&str>,
    platform: &str,
    platform_conversation_id: &str,
    platform_conversation_type: &str,
    platform_sender_id: Option<&str>,
    agent_api_key_id: &str,
    default_agent: bool,
    allow_agent_initiated: bool,
    expected_callback: Option<&str>,
    dedicate_agent_key: bool,
) -> AppResult<ChannelConversation> {
    // Verify the API key exists and belongs to the user
    let api_key = db
        .collection::<ApiKey>(API_KEYS)
        .find_one(doc! { "_id": agent_api_key_id, "user_id": user_id, "is_active": true })
        .await?
        .ok_or_else(|| AppError::NotFound(format!("API key not found: {agent_api_key_id}")))?;

    ensure_route_agent(&api_key, user_id)?;
    if let Some(bot_id) = channel_bot_id {
        super::platform_bot_authority::refuse_platform_bot(db, bot_id).await?;
    }

    let now = Utc::now();
    let conversation = ChannelConversation {
        activity_callback: None,
        id: uuid::Uuid::new_v4().to_string(),
        user_id: user_id.to_string(),
        channel_bot_id: channel_bot_id.map(String::from),
        platform: platform.to_string(),
        platform_conversation_id: platform_conversation_id.to_string(),
        platform_conversation_type: platform_conversation_type.to_string(),
        platform_sender_id: platform_sender_id.map(String::from),
        agent_api_key_id: agent_api_key_id.to_string(),
        default_agent,
        allow_agent_initiated,
        is_active: true,
        last_message_at: None,
        created_at: now,
        updated_at: now,
    };

    if channel_bot_id.is_some() {
        insert_bot_conversation(db, &conversation, expected_callback, dedicate_agent_key).await?;
    } else {
        insert_device_conversation(db, &conversation).await?;
    }

    Ok(conversation)
}

/// Write-fence a route's agent key inside the route transaction, so binding a
/// key conflicts with a concurrent revocation (for example manager conversion)
/// instead of leaving an active route on a revoked key.
pub(crate) async fn fence_route_key(
    db: &mongodb::Database,
    key_id: &str,
    session: &mut mongodb::ClientSession,
) -> AppResult<()> {
    if !crate::services::key_service::client_keys::fence_current(
        db,
        session,
        doc! {"_id": key_id, "is_active": true},
        doc! {"$inc": {"route_binding_revision": 1_i64}},
    )
    .await?
    {
        return Err(AppError::Conflict(
            "Route agent key is no longer active".into(),
        ));
    }
    Ok(())
}

async fn insert_device_conversation(
    db: &mongodb::Database,
    conversation: &ChannelConversation,
) -> AppResult<()> {
    use super::api_key_mutation_service::{map_transaction_error, transaction_result};
    let db = db.clone();
    let conversation = conversation.clone();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run2(async move |session| {
            let result: AppResult<()> = async {
                fence_route_key(&db, &conversation.agent_api_key_id, session).await?;
                super::channel_guest_access::relay::require_assignment_in_session(
                    &db,
                    session,
                    &conversation.agent_api_key_id,
                    None,
                )
                .await?;
                db.collection::<ChannelConversation>(COLLECTION_NAME)
                    .insert_one(&conversation)
                    .session(&mut *session)
                    .await?;
                Ok(())
            }
            .await;
            transaction_result(result)
        })
        .await
        .map_err(map_transaction_error)
}

async fn insert_bot_conversation(
    db: &mongodb::Database,
    conversation: &ChannelConversation,
    expected_callback: Option<&str>,
    dedicate_agent_key: bool,
) -> AppResult<()> {
    use super::api_key_mutation_service::{map_transaction_error, transaction_result};
    let expected_callback = expected_callback.map(str::to_owned);
    let db = db.clone();
    let conversation = conversation.clone();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run2(async move |session| {
            let result: AppResult<()> =
                async {
                    let bot_id = conversation.channel_bot_id.as_deref().expect("bot route");
                    // Serialize route creation against ownership transfer on the bot row.
                    let bot = db
                        .collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
                        .update_one(
                            doc! { "_id": bot_id, "user_id": &conversation.user_id,
                            "platform": &conversation.platform, "is_active": true,
                            "platform_profile_id": {"$exists": false}, "platform_installation_id": {"$exists": false},
                            "platform_entry_version":{"$exists":false},"platform_entry_pending":{"$exists":false} },
                            doc! { "$inc": { "route_revision": 1_i64 } },
                        )
                        .session(&mut *session)
                        .await?;
                    if bot.matched_count != 1 {
                        return Err(AppError::Conflict(
                            "Channel bot changed owner or is no longer active".into(),
                        ));
                    }
                    super::platform_bot_authority::fence_personal_routes(
                        &db,
                        bot_id,
                        &conversation.user_id,
                        session,
                    )
                    .await?;
                    fence_route_key(&db, &conversation.agent_api_key_id, session).await?;
                    super::channel_guest_access::relay::require_assignment_in_session(
                        &db, session, &conversation.agent_api_key_id, Some(&conversation.id),
                    ).await?;
                    if let Some(callback) = &expected_callback {
                        let key = db.collection::<ApiKey>(API_KEYS).find_one(doc! {
                            "_id": &conversation.agent_api_key_id, "user_id": &conversation.user_id,
                            "is_active": true, "callback_url": callback,
                        }).session(&mut *session).await?;
                        let key = key.ok_or_else(|| AppError::Conflict("The specialist callback changed during setup".into()))?;
                        ensure_route_agent(&key, &conversation.user_id)?;
                        if db.collection::<ChannelConversation>(COLLECTION_NAME).find_one(doc! {
                            "channel_bot_id": bot_id, "is_active": true, "$or": [
                                {"user_id": &conversation.user_id, "default_agent": true, "retired_by_transfer": {"$ne": true}},
                                {"platform_conversation_id": "*", "platform_sender_id": null}
                            ],
                        }).session(&mut *session).await?.is_some() {
                            return Err(AppError::Conflict("This bot has another default or unscoped wildcard route".into()));
                        }
                    } else if conversation.default_agent {
                        db.collection::<ChannelConversation>(COLLECTION_NAME).update_many(
                    doc! { "channel_bot_id": bot_id, "user_id": &conversation.user_id,
                        "default_agent": true, "is_active": true },
                    doc! { "$set": { "default_agent": false, "is_active": false,
                        "updated_at": bson::DateTime::from_chrono(conversation.updated_at) } },
                ).session(&mut *session).await?;
                    }
                    if dedicate_agent_key {
                        super::channel_guest_access::relay::dedicate_key_in_session(
                            &db, session, &conversation, &conversation.agent_api_key_id,
                        ).await?;
                    }
                    db.collection::<ChannelConversation>(COLLECTION_NAME)
                        .insert_one(&conversation)
                        .session(&mut *session)
                        .await?;
                    Ok(())
                }
                .await;
            transaction_result(result)
        })
        .await
        .map_err(map_transaction_error)
}

pub(crate) async fn guest_access_state(
    db: &mongodb::Database,
    route: &ChannelConversation,
) -> AppResult<&'static str> {
    use super::channel_guest_access::{GuestMode, relay};
    let Some(bot_id) = route.channel_bot_id.as_deref().filter(|_| route.is_active) else {
        return Ok("ordinary");
    };
    let bot = super::channel_bot_service::get_bot(db, bot_id).await?;
    if bot.user_id != route.user_id
        || super::channel_guest_access::select_rollout_for_bot(db, &bot).await? == GuestMode::Legacy
    {
        return Ok("ordinary");
    }
    if relay::is_hosted_route(db, bot_id, &route.id, &route.agent_api_key_id).await? {
        return Ok("hosted");
    }
    match relay::external_route_status(db, route).await {
        Ok(relay::ExternalRouteStatus::Ready) => Ok("guest_access"),
        Ok(relay::ExternalRouteStatus::DedicatedKeyRequired) => {
            Ok("ordinary_dedicated_key_required")
        }
        Ok(relay::ExternalRouteStatus::LegacyCallbackPending) => {
            Ok("ordinary_legacy_callback_pending")
        }
        Err(AppError::Forbidden(_)) => Ok("guest_access_key_unavailable"),
        Err(error) => Err(error),
    }
}

/// List active conversations for a user, optionally filtered by bot.
pub async fn list_conversations(
    db: &mongodb::Database,
    user_id: &str,
    channel_bot_id: Option<&str>,
) -> AppResult<Vec<ChannelConversation>> {
    let mut filter = doc! { "user_id": user_id, "is_active": true };
    if let Some(bot_id) = channel_bot_id {
        filter.insert("channel_bot_id", bot_id);
    }

    let mut conversations: Vec<ChannelConversation> = db
        .collection::<ChannelConversation>(COLLECTION_NAME)
        .find(filter)
        .sort(doc! { "created_at": -1 })
        .await?
        .try_collect()
        .await?;
    include_message_history_times(db, user_id, &mut conversations).await?;
    Ok(conversations)
}

/// Older senders recorded outbound history without advancing the route timestamp.
/// Read at most one indexed history entry per bot route, within its owner's scope.
pub(crate) async fn include_message_history_times(
    db: &mongodb::Database,
    owner: &str,
    routes: &mut [ChannelConversation],
) -> AppResult<()> {
    #[derive(serde::Deserialize)]
    struct Latest {
        #[serde(rename = "_id")]
        id: String,
        at: bson::DateTime,
    }
    let mut by_id: std::collections::HashMap<_, _> = routes
        .iter_mut()
        .filter(|route| route.channel_bot_id.is_some())
        .map(|route| (route.id.as_str(), &mut route.last_message_at))
        .collect();
    if by_id.is_empty() {
        return Ok(());
    }
    let ids: Vec<_> = by_id.keys().copied().collect();
    let mut latest = db
        .collection::<ChannelConversation>(COLLECTION_NAME)
        .aggregate([
            doc! { "$match": { "_id": { "$in": ids }, "user_id": owner } },
            doc! { "$lookup": {
                "from": crate::models::channel_message::COLLECTION_NAME,
                "localField": "_id",
                "foreignField": "conversation_id",
                "pipeline": [
                    { "$match": { "user_id": owner } },
                    { "$sort": { "created_at": -1 } }, { "$limit": 1 },
                    { "$project": { "_id": 0, "created_at": 1 } },
                ],
                "as": "message",
            }},
            doc! { "$unwind": "$message" },
            doc! { "$project": { "at": "$message.created_at" } },
        ])
        .with_type::<Latest>()
        .await?;
    while let Some(message) = latest.try_next().await? {
        if let Some(at) = by_id.remove(message.id.as_str()) {
            *at = (*at).max(Some(message.at.to_chrono()));
        }
    }
    Ok(())
}

/// Update a conversation routing rule.
pub async fn update_conversation(
    db: &mongodb::Database,
    conversation_id: &str,
    user_id: &str,
    agent_api_key_id: Option<&str>,
    default_agent: Option<bool>,
    is_active: Option<bool>,
    allow_agent_initiated: Option<bool>,
) -> AppResult<ChannelConversation> {
    update_conversation_with_guest_key(
        db,
        conversation_id,
        user_id,
        agent_api_key_id,
        default_agent,
        is_active,
        allow_agent_initiated,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn update_conversation_with_guest_key(
    db: &mongodb::Database,
    conversation_id: &str,
    user_id: &str,
    agent_api_key_id: Option<&str>,
    default_agent: Option<bool>,
    is_active: Option<bool>,
    allow_agent_initiated: Option<bool>,
    dedicate_agent_key: Option<bool>,
) -> AppResult<ChannelConversation> {
    let current = db
        .collection::<ChannelConversation>(COLLECTION_NAME)
        .find_one(doc! {"_id": conversation_id, "user_id": user_id, "retired_by_transfer": { "$ne": true }})
        .await?
        .ok_or_else(|| AppError::NotFound("Conversation not found".into()))?;
    if let Some(bot_id) = current.channel_bot_id.as_deref() {
        super::platform_bot_authority::require_personal_routes(db, bot_id).await?;
    }
    // Permission reductions remain available even when the route's key is unusable.
    if agent_api_key_id.is_some()
        || is_active == Some(true)
        || default_agent == Some(true)
        || allow_agent_initiated == Some(true)
    {
        let key = db
            .collection::<ApiKey>(API_KEYS)
            .find_one(doc! {"_id": agent_api_key_id.unwrap_or(&current.agent_api_key_id)})
            .await?
            .ok_or_else(|| AppError::NotFound("Route agent key is unavailable".into()))?;
        crate::services::key_service::client_keys::require_current(db, &key).await?;
        ensure_route_agent(&key, user_id)?;
    }
    let mut set_doc = doc! {
        "updated_at": bson::DateTime::from_chrono(Utc::now()),
    };

    if let Some(key_id) = agent_api_key_id {
        set_doc.insert("agent_api_key_id", key_id);
        set_doc.insert("activity_callback", bson::Bson::Null);
    }

    if let Some(active) = is_active {
        set_doc.insert("is_active", active);
    }

    if let Some(allowed) = allow_agent_initiated {
        set_doc.insert("allow_agent_initiated", allowed);
    }

    if default_agent == Some(true) && current.channel_bot_id.is_none() {
        return Err(AppError::ValidationError(
            "default_agent cannot be set on device conversations".into(),
        ));
    }
    if let Some(default) = default_agent {
        set_doc.insert("default_agent", default);
    }
    if current.channel_bot_id.is_some() {
        return mutate_bot_conversation(
            db,
            &current,
            set_doc,
            default_agent == Some(true),
            dedicate_agent_key,
        )
        .await;
    }
    if dedicate_agent_key.is_some() {
        return Err(AppError::ValidationError(
            "Device routes do not use guest access keys".into(),
        ));
    }

    if let Some(key) = widened_route_key(&set_doc, &current).map(str::to_owned) {
        use super::api_key_mutation_service::{map_transaction_error, transaction_result};
        let db = db.clone();
        let (conversation_id, user_id) = (conversation_id.to_owned(), user_id.to_owned());
        let mut session = db.client().start_session().await?;
        return session
            .start_transaction()
            .and_run2(async move |session| {
                let result: AppResult<ChannelConversation> = async {
                    fence_route_key(&db, &key, session).await?;
                    super::channel_guest_access::relay::require_assignment_in_session(
                        &db, session, &key, None,
                    ).await?;
                    let mut filter = doc! { "_id": &conversation_id, "user_id": &user_id, "retired_by_transfer": { "$ne": true } };
                    pin_fenced_key(&mut filter, &set_doc, &key);
                    db.collection::<ChannelConversation>(COLLECTION_NAME)
                        .find_one_and_update(filter, doc! { "$set": set_doc.clone() })
                        .return_document(mongodb::options::ReturnDocument::After)
                        .session(&mut *session)
                        .await?
                        .ok_or_else(|| AppError::NotFound(format!("Conversation not found: {conversation_id}")))
                }
                .await;
                transaction_result(result)
            })
            .await
            .map_err(map_transaction_error);
    }

    let updated = db
        .collection::<ChannelConversation>(COLLECTION_NAME)
        .find_one_and_update(
            doc! { "_id": conversation_id, "user_id": user_id, "retired_by_transfer": { "$ne": true } },
            doc! { "$set": set_doc },
        )
        .return_document(mongodb::options::ReturnDocument::After)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("Conversation not found: {conversation_id}")))?;

    Ok(updated)
}

/// Soft-delete a conversation routing rule.
pub async fn delete_conversation(
    db: &mongodb::Database,
    conversation_id: &str,
    user_id: &str,
) -> AppResult<()> {
    let current = db
        .collection::<ChannelConversation>(COLLECTION_NAME)
        .find_one(doc! {"_id": conversation_id, "user_id": user_id})
        .await?
        .ok_or_else(|| AppError::NotFound("Conversation not found".into()))?;
    // Deleting an already inactive route changes nothing, so account and
    // channel cleanup succeed even after the bot came under platform control.
    if !current.is_active {
        return Ok(());
    }
    if let Some(bot_id) = current.channel_bot_id.as_deref() {
        // Removing a route only narrows access: orphaned and transferred routes
        // keep the unconditional soft-delete; platform bots stay fenced.
        let fenced = db
            .collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .find_one(doc! {"_id": bot_id, "user_id": user_id})
            .projection(doc! {"_id": 1})
            .await?
            .is_some()
            && db
                .collection::<bson::Document>(COLLECTION_NAME)
                .find_one(doc! {"_id": conversation_id, "retired_by_transfer": {"$ne": true}})
                .projection(doc! {"_id": 1})
                .await?
                .is_some();
        if fenced {
            super::platform_bot_authority::require_personal_routes(db, bot_id).await?;
            mutate_bot_conversation(
                db,
                &current,
                doc! {"is_active": false, "updated_at": bson::DateTime::now()},
                false,
                None,
            )
            .await?;
            return Ok(());
        }
    }
    let now = bson::DateTime::from_chrono(Utc::now());
    let result = db
        .collection::<ChannelConversation>(COLLECTION_NAME)
        .update_one(
            doc! { "_id": conversation_id, "user_id": user_id },
            doc! { "$set": {
                "is_active": false,
                "updated_at": now,
            }},
        )
        .await?;

    if result.matched_count == 0 {
        return Err(AppError::NotFound(format!(
            "Conversation not found: {conversation_id}"
        )));
    }

    Ok(())
}

/// The key a route update binds or re-enables; reductions need no key fence.
/// Re-enabling keeps the route's key, so require the route to still hold the
/// key that was fenced; a concurrent rebind must not be re-enabled unfenced.
fn pin_fenced_key(filter: &mut bson::Document, set: &bson::Document, key: &str) {
    if !set.contains_key("agent_api_key_id") {
        filter.insert("agent_api_key_id", key);
    }
}

fn widened_route_key<'a>(
    set: &'a bson::Document,
    current: &'a ChannelConversation,
) -> Option<&'a str> {
    let rebinds = set.get_str("agent_api_key_id").ok();
    if rebinds.is_some() || set.get_bool("is_active") == Ok(true) {
        return Some(rebinds.unwrap_or(&current.agent_api_key_id));
    }
    None
}

async fn mutate_bot_conversation(
    db: &mongodb::Database,
    current: &ChannelConversation,
    set: bson::Document,
    default: bool,
    dedicate_agent_key: Option<bool>,
) -> AppResult<ChannelConversation> {
    use super::api_key_mutation_service::{map_transaction_error, transaction_result};
    let db = db.clone();
    let current = current.clone();
    let mut session = db.client().start_session().await?;
    session.start_transaction().and_run2(async move |session| {
        let result: AppResult<_> = async {
            let bot = current.channel_bot_id.as_deref().expect("bot conversation");
            super::platform_bot_authority::fence_personal_routes(&db, bot, &current.user_id, session).await?;
            let mut filter = doc! {"_id": &current.id, "user_id": &current.user_id, "channel_bot_id": bot, "retired_by_transfer": {"$ne": true}};
            if let Some(key) = widened_route_key(&set, &current) {
                fence_route_key(&db, key, session).await?;
                super::channel_guest_access::relay::require_assignment_in_session(
                    &db, session, key, Some(&current.id),
                ).await?;
                pin_fenced_key(&mut filter, &set, key);
            }
            if dedicate_agent_key == Some(false) {
                filter.insert("agent_api_key_id", &current.agent_api_key_id);
                super::channel_guest_access::relay::release_unused_key_in_session(
                    &db, session, &current,
                ).await?;
            }
            if dedicate_agent_key == Some(true) {
                let key = set.get_str("agent_api_key_id").unwrap_or(&current.agent_api_key_id);
                if !set.get_bool("is_active").unwrap_or(current.is_active) {
                    return Err(AppError::Conflict("Enable the route before dedicating its key".into()));
                }
                fence_route_key(&db, key, session).await?;
                filter.insert("agent_api_key_id", &current.agent_api_key_id);
                super::channel_guest_access::relay::dedicate_key_in_session(
                    &db, session, &current, key,
                ).await?;
            }
            let reconcile_default = if !default
                && super::channel_adapters::meta::is_meta(&current.platform)
                && set.get_bool("is_active") == Ok(true)
            {
                let live = db.collection::<ChannelConversation>(COLLECTION_NAME)
                    .find_one(filter.clone()).session(&mut *session).await?
                    .ok_or_else(|| AppError::Conflict("Conversation changed before update".into()))?;
                set.get_bool("default_agent").unwrap_or(live.default_agent)
            } else { default };
            if reconcile_default {
                db.collection::<ChannelConversation>(COLLECTION_NAME).update_many(
                    doc! {"channel_bot_id": bot, "user_id": &current.user_id, "default_agent": true, "is_active": true, "_id": {"$ne": &current.id}},
                    doc! {"$set": {"default_agent": false, "updated_at": bson::DateTime::now()}}
                ).session(&mut *session).await?;
            }
            db.collection::<ChannelConversation>(COLLECTION_NAME).find_one_and_update(
                filter,
                doc! {"$set": set.clone(), "$inc":{"guest_relay_assignment_revision":1_i64}}
            ).return_document(mongodb::options::ReturnDocument::After).session(&mut *session).await?
                .ok_or_else(|| AppError::Conflict("Conversation changed before update".into()))
        }.await;
        transaction_result(result)
    }).await.map_err(map_transaction_error)
}

/// Update the `last_message_at` timestamp on a conversation.
pub async fn touch_conversation(db: &mongodb::Database, conversation_id: &str) -> AppResult<()> {
    let now = bson::DateTime::from_chrono(Utc::now());
    db.collection::<ChannelConversation>(COLLECTION_NAME)
        .update_one(
            doc! { "_id": conversation_id },
            doc! { "$max": { "last_message_at": now, "updated_at": now } },
        )
        .await?;
    Ok(())
}

/// Retire rollback routes by the dedicated credential, including routes whose
/// creation succeeded before the channel stored the returned route id.
pub(crate) async fn retire_key_routes_in_session(
    db: &mongodb::Database,
    owner: &str,
    bot: &str,
    key: &str,
    session: &mut mongodb::ClientSession,
) -> AppResult<()> {
    db.collection::<ChannelConversation>(COLLECTION_NAME).update_many(
        doc! {"user_id":owner,"channel_bot_id":bot,"agent_api_key_id":key},
        doc! {"$set":{"is_active":false,"default_agent":false,"updated_at":bson::DateTime::now()}},
    ).session(session).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::*;

    fn make_api_key(key_id: &str, user_id: &str, callback_url: Option<&str>) -> ApiKey {
        ApiKey {
            permission_policy_id: None,
            id: key_id.to_string(),
            user_id: user_id.to_string(),
            name: "test-agent".to_string(),
            key_prefix: "nyxid_ag".to_string(),
            key_hash: "deadbeef".repeat(8),
            scopes: "read write".to_string(),
            last_used_at: None,
            expires_at: None,
            is_active: true,
            created_at: Utc::now(),
            rotation_predecessor_id: None,
            client_ownership: None,
            machine_external_grants_present: false,
            state_version: 1,
            updated_at: Some(Utc::now()),
            description: None,
            allowed_service_ids: vec![],
            allowed_platform_service_ids: Vec::new(),
            assistant_group_id: None,
            assistant_agent_owner_id: None,
            assistant_operation_scopes: Default::default(),
            allowed_node_ids: vec![],
            allow_all_services: true,
            allow_auto_connected_services: false,
            allow_all_nodes: true,
            rate_limit_per_second: None,
            rate_limit_burst: None,
            platform: None,
            callback_url: callback_url.map(String::from),
            purpose: Default::default(),
            scheduled_write_enabled: false,
        }
    }

    async fn seed_bot(db: &mongodb::Database, bot_id: &str, user_id: &str, platform: &str) {
        db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .insert_one(doc! {
                "_id": bot_id,
                "user_id": user_id,
                "platform": platform,
                "is_active": true,
                "ownership_version": 0_i64,
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn platform_onboarding_manager_refuses_alternate_setters_and_cached_dispatch() {
        let db = connect_transaction_test_database("platform_manager_routes").await;
        let owner = uuid::Uuid::new_v4().to_string();
        let bot = uuid::Uuid::new_v4().to_string();
        let key = uuid::Uuid::new_v4().to_string();
        seed_bot(&db, &bot, &owner, "telegram").await;
        db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &bot},
                doc! {"$set": {"credential_source": "telegram_manager"}},
            )
            .await
            .unwrap();
        db.collection::<bson::Document>(crate::models::platform_bot_config::COLLECTION_NAME)
            .insert_one(doc! {"_id": uuid::Uuid::new_v4().to_string(), "channel_bot_id": &bot, "manager_bot_id": "123", "enabled": false}).await.unwrap();
        db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &bot},
                doc! {"$set": {"platform_profile_id": "profile"}},
            )
            .await
            .unwrap();

        db.collection::<ApiKey>(API_KEYS)
            .insert_one(make_api_key(
                &key,
                &owner,
                Some("https://agent.test/callback"),
            ))
            .await
            .unwrap();

        for default in [false, true] {
            let error = create_conversation(
                &db,
                &owner,
                Some(&bot),
                "telegram",
                "chat",
                "private",
                None,
                &key,
                default,
                true,
            )
            .await
            .unwrap_err();
            assert!(matches!(error, AppError::Forbidden(_)));
        }
        assert_eq!(
            db.collection::<ChannelConversation>(COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );

        // Persist an old-writer route to prove ingress and late dispatch do not
        // trust previously authorized exact, sender or default routes.
        for (chat, sender, default) in [
            ("chat", None, false),
            ("group", Some("sender"), false),
            ("*", None, true),
        ] {
            let now = Utc::now();
            let conversation = ChannelConversation {
                activity_callback: None,
                id: uuid::Uuid::new_v4().to_string(),
                user_id: owner.clone(),
                channel_bot_id: Some(bot.clone()),
                platform: "telegram".into(),
                platform_conversation_id: chat.into(),
                platform_conversation_type: "private".into(),
                platform_sender_id: sender.map(str::to_owned),
                agent_api_key_id: key.clone(),
                default_agent: default,
                allow_agent_initiated: true,
                is_active: true,
                last_message_at: None,
                created_at: now,
                updated_at: now,
            };
            db.collection::<ChannelConversation>(COLLECTION_NAME)
                .insert_one(&conversation)
                .await
                .unwrap();
            assert!(
                resolve_agent(&db, &bot, chat, sender, &owner)
                    .await
                    .unwrap()
                    .is_none()
            );
            let route = AgentRoute {
                conversation: conversation.clone(),
                callback_url: "https://agent.test/callback".into(),
                api_key_id: key.clone(),
            };
            assert!(matches!(
                load_callback_key(&db, &route, &owner).await,
                Err(AppError::Forbidden(_))
            ));
            for active in [false, true] {
                assert!(matches!(
                    update_conversation(
                        &db,
                        &conversation.id,
                        &owner,
                        Some(&key),
                        Some(true),
                        Some(active),
                        Some(true)
                    )
                    .await,
                    Err(AppError::Forbidden(_))
                ));
            }
            assert!(matches!(
                delete_conversation(&db, &conversation.id, &owner).await,
                Err(AppError::Forbidden(_))
            ));
            let persisted = db
                .collection::<ChannelConversation>(COLLECTION_NAME)
                .find_one(doc! {"_id": &conversation.id})
                .await
                .unwrap()
                .unwrap();
            assert!(persisted.is_active);
            assert_eq!(persisted.default_agent, default);
        }
        assert!(
            resolve_agent(&db, &bot, "unmatched", Some("administrator"), &owner)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn platform_onboarding_preserves_personal_route_creation_and_default_dispatch() {
        let db = connect_transaction_test_database("platform_personal_routes").await;
        let owner = uuid::Uuid::new_v4().to_string();
        let bot = uuid::Uuid::new_v4().to_string();
        let key = uuid::Uuid::new_v4().to_string();
        seed_bot(&db, &bot, &owner, "telegram").await;
        db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &bot},
                doc! {"$set": {"credential_source": "telegram_manager"}},
            )
            .await
            .unwrap();

        db.collection::<ApiKey>(API_KEYS)
            .insert_one(make_api_key(
                &key,
                &owner,
                Some("https://agent.test/callback"),
            ))
            .await
            .unwrap();
        let conversation = create_conversation(
            &db,
            &owner,
            Some(&bot),
            "telegram",
            "*",
            "private",
            None,
            &key,
            true,
            false,
        )
        .await
        .unwrap();
        let route = resolve_agent(&db, &bot, "unmatched", Some("owner"), &owner)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(route.conversation.id, conversation.id);
        assert_eq!(
            load_callback_key(&db, &route, &owner).await.unwrap().id,
            key
        );
        update_conversation(
            &db,
            &conversation.id,
            &owner,
            None,
            Some(false),
            Some(false),
            None,
        )
        .await
        .unwrap();
        delete_conversation(&db, &conversation.id, &owner)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn platform_onboarding_route_creation_conflicts_with_concurrent_key_revocation() {
        let db = connect_transaction_test_database("platform_route_key_fence").await;
        let owner = uuid::Uuid::new_v4().to_string();
        let bot = uuid::Uuid::new_v4().to_string();
        seed_bot(&db, &bot, &owner, "telegram").await;
        let key = make_api_key(
            &uuid::Uuid::new_v4().to_string(),
            &owner,
            Some("https://agent.test/callback"),
        );
        db.collection::<ApiKey>(API_KEYS)
            .insert_one(&key)
            .await
            .unwrap();
        // Revocation (as in manager conversion) is written but not yet committed.
        let mut revocation = db.client().start_session().await.unwrap();
        revocation.start_transaction().await.unwrap();
        db.collection::<bson::Document>(API_KEYS)
            .update_one(doc! {"_id": &key.id}, doc! {"$set": {"is_active": false}})
            .session(&mut revocation)
            .await
            .unwrap();
        let creation = {
            let (db, owner, bot, key) = (db.clone(), owner.clone(), bot.clone(), key.id.clone());
            tokio::spawn(async move {
                create_conversation(
                    &db,
                    &owner,
                    Some(&bot),
                    "telegram",
                    "chat",
                    "private",
                    None,
                    &key,
                    false,
                    false,
                )
                .await
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        revocation.commit_transaction().await.unwrap();
        assert!(creation.await.unwrap().is_err());
        assert_eq!(
            db.collection::<ChannelConversation>(COLLECTION_NAME)
                .count_documents(doc! {"channel_bot_id": &bot, "is_active": true})
                .await
                .unwrap(),
            0
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn platform_onboarding_stale_reactivation_cannot_enable_a_rebound_revoked_key() {
        let db = connect_transaction_test_database("platform_route_stale_reactivation").await;
        let owner = uuid::Uuid::new_v4().to_string();
        let bot = uuid::Uuid::new_v4().to_string();
        seed_bot(&db, &bot, &owner, "telegram").await;
        let first = make_api_key(
            &uuid::Uuid::new_v4().to_string(),
            &owner,
            Some("https://agent.test/callback"),
        );
        let mut second = make_api_key(
            &uuid::Uuid::new_v4().to_string(),
            &owner,
            Some("https://agent.test/callback"),
        );
        second.is_active = false;
        let keys = db.collection::<ApiKey>(API_KEYS);
        keys.insert_one(&first).await.unwrap();
        keys.insert_one(&second).await.unwrap();
        let route = create_conversation(
            &db,
            &owner,
            Some(&bot),
            "telegram",
            "chat",
            "private",
            None,
            &first.id,
            false,
            false,
        )
        .await
        .unwrap();
        let mut stale = route.clone();
        stale.is_active = false;
        // Meanwhile the route was paused, rebound to a key that was then revoked.
        db.collection::<ChannelConversation>(COLLECTION_NAME)
            .update_one(
                doc! {"_id": &route.id},
                doc! {"$set": {"is_active": false, "agent_api_key_id": &second.id}},
            )
            .await
            .unwrap();
        assert!(
            mutate_bot_conversation(
                &db,
                &stale,
                doc! {"is_active": true, "updated_at": bson::DateTime::now()},
                false,
                None,
            )
            .await
            .is_err()
        );
        let persisted = db
            .collection::<ChannelConversation>(COLLECTION_NAME)
            .find_one(doc! {"_id": &route.id})
            .await
            .unwrap()
            .unwrap();
        assert!(!persisted.is_active);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn platform_onboarding_inactive_route_on_converted_bot_can_still_be_deleted() {
        let db = connect_transaction_test_database("platform_inactive_route_delete").await;
        let owner = uuid::Uuid::new_v4().to_string();
        let bot = uuid::Uuid::new_v4().to_string();
        seed_bot(&db, &bot, &owner, "telegram").await;
        let key = make_api_key(
            &uuid::Uuid::new_v4().to_string(),
            &owner,
            Some("https://agent.test/callback"),
        );
        db.collection::<ApiKey>(API_KEYS)
            .insert_one(&key)
            .await
            .unwrap();
        let conversation = create_conversation(
            &db,
            &owner,
            Some(&bot),
            "telegram",
            "chat",
            "private",
            None,
            &key.id,
            true,
            true,
        )
        .await
        .unwrap();
        // Conversion marks the bot and deactivates its routes; account and
        // channel cleanup must still be able to remove them.
        db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &bot},
                doc! {"$set": {"platform_profile_id": "profile"}},
            )
            .await
            .unwrap();
        db.collection::<ChannelConversation>(COLLECTION_NAME)
            .update_one(
                doc! {"_id": &conversation.id},
                doc! {"$set": {"is_active": false}},
            )
            .await
            .unwrap();
        delete_conversation(&db, &conversation.id, &owner)
            .await
            .unwrap();
        let persisted = db
            .collection::<ChannelConversation>(COLLECTION_NAME)
            .find_one(doc! {"_id": &conversation.id})
            .await
            .unwrap()
            .unwrap();
        assert!(!persisted.is_active);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn platform_onboarding_deleted_bot_rejects_orphan_routes_and_cached_callback() {
        let db = connect_transaction_test_database("platform_orphan_route").await;
        let owner = uuid::Uuid::new_v4().to_string();
        let bot = uuid::Uuid::new_v4().to_string();
        seed_bot(&db, &bot, &owner, "telegram").await;
        let key = make_api_key(
            &uuid::Uuid::new_v4().to_string(),
            &owner,
            Some("https://agent.test/callback"),
        );
        db.collection::<ApiKey>(API_KEYS)
            .insert_one(&key)
            .await
            .unwrap();
        let conversation = create_conversation(
            &db,
            &owner,
            Some(&bot),
            "telegram",
            "chat",
            "private",
            None,
            &key.id,
            true,
            true,
        )
        .await
        .unwrap();
        let route = resolve_agent(&db, &bot, "chat", None, &owner)
            .await
            .unwrap()
            .unwrap();
        db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .delete_one(doc! {"_id": &bot})
            .await
            .unwrap();
        assert!(
            resolve_agent(&db, &bot, "chat", None, &owner)
                .await
                .unwrap()
                .is_none()
        );
        assert!(load_callback_key(&db, &route, &owner).await.is_err());
        assert!(
            update_conversation(&db, &conversation.id, &owner, None, Some(true), None, None)
                .await
                .is_err()
        );
        delete_conversation(&db, &conversation.id, &owner)
            .await
            .unwrap();
        let persisted = db
            .collection::<ChannelConversation>(COLLECTION_NAME)
            .find_one(doc! {"_id": &conversation.id})
            .await
            .unwrap()
            .unwrap();
        assert!(!persisted.is_active);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn test_create_conversation() {
        let Some(db) = connect_test_database("chan_route_create").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let bot_id = uuid::Uuid::new_v4().to_string();
        db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .insert_one(doc! { "_id": &bot_id, "user_id": &user_id, "platform": "telegram", "is_active": true })
            .await.unwrap();
        let key_id = uuid::Uuid::new_v4().to_string();

        db.collection::<ApiKey>(API_KEYS)
            .insert_one(make_api_key(
                &key_id,
                &user_id,
                Some("https://agent.test/callback"),
            ))
            .await
            .unwrap();

        let conv = create_conversation(
            &db,
            &user_id,
            Some(&bot_id),
            "telegram",
            "chat_123",
            "private",
            None,
            &key_id,
            false,
            false,
        )
        .await
        .unwrap();

        assert_eq!(conv.user_id, user_id);
        assert_eq!(conv.channel_bot_id.as_deref(), Some(bot_id.as_str()));
        assert_eq!(conv.platform, "telegram");
        assert_eq!(conv.platform_conversation_id, "chat_123");
        assert!(conv.is_active);
        assert!(!conv.default_agent);
    }

    #[tokio::test]
    async fn test_create_conversation_no_callback_url_rejected() {
        let Some(db) = connect_test_database("chan_route_nocb").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let bot_id = uuid::Uuid::new_v4().to_string();
        db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .insert_one(doc! { "_id": &bot_id, "user_id": &user_id, "platform": "telegram", "is_active": true })
            .await.unwrap();
        let key_id = uuid::Uuid::new_v4().to_string();

        db.collection::<ApiKey>(API_KEYS)
            .insert_one(make_api_key(&key_id, &user_id, None))
            .await
            .unwrap();

        let err = create_conversation(
            &db,
            &user_id,
            Some(&bot_id),
            "telegram",
            "chat_456",
            "private",
            None,
            &key_id,
            false,
            false,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn test_resolve_agent_exact_conversation_match() {
        let Some(db) = connect_test_database("chan_route_exact").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let bot_id = uuid::Uuid::new_v4().to_string();
        db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .insert_one(doc! { "_id": &bot_id, "user_id": &user_id, "platform": "telegram", "is_active": true })
            .await.unwrap();
        let key_id = uuid::Uuid::new_v4().to_string();

        db.collection::<ApiKey>(API_KEYS)
            .insert_one(make_api_key(
                &key_id,
                &user_id,
                Some("https://agent.test/hook"),
            ))
            .await
            .unwrap();

        let conv = create_conversation(
            &db,
            &user_id,
            Some(&bot_id),
            "telegram",
            "chat_789",
            "group",
            None,
            &key_id,
            false,
            false,
        )
        .await
        .unwrap();

        let route = resolve_agent(&db, &bot_id, "chat_789", None, &user_id)
            .await
            .unwrap();
        assert!(route.is_some());
        let route = route.unwrap();
        assert_eq!(route.conversation.id, conv.id);
        assert_eq!(route.callback_url, "https://agent.test/hook");
        assert_eq!(route.api_key_id, key_id);
    }

    #[tokio::test]
    async fn test_resolve_agent_default_fallback() {
        let Some(db) = connect_test_database("chan_route_default").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let bot_id = uuid::Uuid::new_v4().to_string();
        db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .insert_one(doc! { "_id": &bot_id, "user_id": &user_id, "platform": "telegram", "is_active": true })
            .await.unwrap();
        let key_id = uuid::Uuid::new_v4().to_string();

        db.collection::<ApiKey>(API_KEYS)
            .insert_one(make_api_key(
                &key_id,
                &user_id,
                Some("https://default.test/cb"),
            ))
            .await
            .unwrap();

        create_conversation(
            &db,
            &user_id,
            Some(&bot_id),
            "telegram",
            "*",
            "private",
            None,
            &key_id,
            true,
            false,
        )
        .await
        .unwrap();

        let route = resolve_agent(&db, &bot_id, "unknown_chat", None, &user_id)
            .await
            .unwrap();
        assert!(route.is_some());
        assert_eq!(route.unwrap().callback_url, "https://default.test/cb");
    }

    #[tokio::test]
    async fn test_resolve_agent_no_route() {
        let Some(db) = connect_test_database("chan_route_none").await else {
            return;
        };
        let bot_id = uuid::Uuid::new_v4().to_string();

        let route = resolve_agent(&db, &bot_id, "nonexistent", None, "nobody")
            .await
            .unwrap();
        assert!(route.is_none());
    }

    #[tokio::test]
    async fn test_list_and_delete_conversation() {
        let Some(db) = connect_test_database("chan_route_list_del").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let bot_id = uuid::Uuid::new_v4().to_string();
        db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .insert_one(doc! { "_id": &bot_id, "user_id": &user_id, "platform": "discord", "is_active": true })
            .await.unwrap();
        let key_id = uuid::Uuid::new_v4().to_string();

        db.collection::<ApiKey>(API_KEYS)
            .insert_one(make_api_key(&key_id, &user_id, Some("https://x.test/cb")))
            .await
            .unwrap();

        let conv = create_conversation(
            &db,
            &user_id,
            Some(&bot_id),
            "discord",
            "guild_1",
            "group",
            None,
            &key_id,
            false,
            false,
        )
        .await
        .unwrap();

        let list = list_conversations(&db, &user_id, Some(&bot_id))
            .await
            .unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, conv.id);

        delete_conversation(&db, &conv.id, &user_id).await.unwrap();

        let list_after = list_conversations(&db, &user_id, Some(&bot_id))
            .await
            .unwrap();
        assert!(list_after.is_empty());
    }

    #[tokio::test]
    async fn route_list_counts_outbound_history_for_the_same_owner_and_route() {
        let db = connect_transaction_test_database("channel_route_last_message").await;
        let routes = db.collection::<bson::Document>(COLLECTION_NAME);
        let messages =
            db.collection::<bson::Document>(crate::models::channel_message::COLLECTION_NAME);
        let latest = bson::DateTime::now();
        let earlier = bson::DateTime::from_millis(latest.timestamp_millis() - 1000);
        let other_owner_time = bson::DateTime::from_millis(latest.timestamp_millis() + 1000);
        for (id, default, last) in [
            ("dedicated", false, None),
            ("default", true, Some(earlier)),
            ("mixed", false, Some(earlier)),
            ("empty", false, None),
        ] {
            routes.insert_one(doc! {
                "_id": id, "user_id": "owner", "channel_bot_id": "bot",
                "platform": "telegram", "platform_conversation_id": if default { "*" } else { id },
                "platform_conversation_type": "private", "default_agent": default,
                "agent_api_key_id": "key", "is_active": true, "last_message_at": last,
                "created_at": earlier, "updated_at": earlier,
            }).await.unwrap();
        }
        for (route, owner, direction, at) in [
            ("dedicated", "owner", "outbound", latest),
            ("default", "owner", "inbound", earlier),
            ("mixed", "owner", "inbound", earlier),
            ("mixed", "owner", "outbound", latest),
            ("dedicated", "other-owner", "outbound", other_owner_time),
            ("empty", "other-owner", "inbound", latest),
        ] {
            messages.insert_one(doc! {
                "conversation_id": route, "user_id": owner, "direction": direction, "created_at": at,
            }).await.unwrap();
        }
        let list = list_conversations(&db, "owner", Some("bot")).await.unwrap();
        assert_eq!(list.len(), 4);
        for (id, expected) in [
            ("dedicated", Some(latest)),
            ("default", Some(earlier)),
            ("mixed", Some(latest)),
            ("empty", None),
        ] {
            let row = list.iter().find(|row| row.id == id).unwrap();
            assert_eq!(
                row.last_message_at,
                expected.map(bson::DateTime::to_chrono),
                "{id}"
            );
        }
        let sent = crate::services::channel_relay_service::store_outbound_message(
            &db,
            "bot",
            "empty",
            "owner",
            "telegram",
            "key",
            None,
            Some("accepted"),
            Some("empty"),
            "text",
            None,
        )
        .await
        .unwrap();
        let stored_route = routes
            .find_one(doc! { "_id": "empty" })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            stored_route
                .get_datetime("last_message_at")
                .unwrap()
                .timestamp_millis(),
            sent.created_at.timestamp_millis()
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn test_touch_conversation() {
        let Some(db) = connect_test_database("chan_route_touch").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let bot_id = uuid::Uuid::new_v4().to_string();
        db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .insert_one(
                doc! { "_id": &bot_id, "user_id": &user_id, "platform": "lark", "is_active": true },
            )
            .await
            .unwrap();
        let key_id = uuid::Uuid::new_v4().to_string();

        db.collection::<ApiKey>(API_KEYS)
            .insert_one(make_api_key(&key_id, &user_id, Some("https://t.test/cb")))
            .await
            .unwrap();

        let conv = create_conversation(
            &db,
            &user_id,
            Some(&bot_id),
            "lark",
            "chat_t",
            "private",
            None,
            &key_id,
            false,
            false,
        )
        .await
        .unwrap();
        assert!(conv.last_message_at.is_none());

        touch_conversation(&db, &conv.id).await.unwrap();

        let updated = db
            .collection::<ChannelConversation>(COLLECTION_NAME)
            .find_one(doc! { "_id": &conv.id })
            .await
            .unwrap()
            .unwrap();
        assert!(updated.last_message_at.is_some());
    }
    #[tokio::test]
    async fn route_writes_resolution_and_final_callback_read_enforce_eligibility() {
        let db = crate::test_utils::connect_transaction_test_database("wa_route_eligibility").await;
        for (name, mutation) in [
            (
                "expired",
                doc! {"expires_at": bson::DateTime::from_chrono(Utc::now()-chrono::Duration::seconds(1))},
            ),
            ("inactive", doc! {"is_active":false}),
            ("owner", doc! {"user_id":"other-owner"}),
            ("assistant", doc! {"platform":"nyxid-assistant"}),
            ("missing_callback", doc! {"callback_url":bson::Bson::Null}),
            ("empty_callback", doc! {"callback_url":"  "}),
        ] {
            let owner = uuid::Uuid::new_v4().to_string();
            let bot = uuid::Uuid::new_v4().to_string();
            seed_bot(&db, &bot, &owner, "whatsapp").await;
            let key = make_api_key(
                &uuid::Uuid::new_v4().to_string(),
                &owner,
                Some("https://agent.test/callback"),
            );
            db.collection::<ApiKey>(API_KEYS)
                .insert_one(&key)
                .await
                .unwrap();
            let route = create_conversation(
                &db,
                &owner,
                Some(&bot),
                "whatsapp",
                "123",
                "private",
                None,
                &key.id,
                false,
                false,
            )
            .await
            .unwrap();
            let resolved = resolve_agent(&db, &bot, "123", None, &owner)
                .await
                .unwrap()
                .unwrap();
            assert!(load_callback_key(&db, &resolved, &owner).await.is_ok());
            db.collection::<ApiKey>(API_KEYS)
                .update_one(doc! {"_id":&key.id}, doc! {"$set":mutation})
                .await
                .unwrap();
            assert!(
                load_callback_key(&db, &resolved, &owner).await.is_err(),
                "final read accepted {name}"
            );
            assert!(
                resolve_agent(&db, &bot, "123", None, &owner)
                    .await
                    .unwrap()
                    .is_none(),
                "resolution accepted {name}"
            );
            assert!(
                create_conversation(
                    &db,
                    &owner,
                    Some(&bot),
                    "whatsapp",
                    "456",
                    "private",
                    None,
                    &key.id,
                    false,
                    false
                )
                .await
                .is_err(),
                "create accepted {name}"
            );
            assert!(
                update_conversation(&db, &route.id, &owner, None, None, Some(true), None)
                    .await
                    .is_err(),
                "enable accepted {name}"
            );
            assert!(
                update_conversation(&db, &route.id, &owner, Some(&key.id), None, None, None)
                    .await
                    .is_err(),
                "replacement accepted {name}"
            );
            assert!(
                update_conversation(&db, &route.id, &owner, None, None, Some(false), None)
                    .await
                    .is_ok(),
                "disable rejected {name}"
            );
        }
    }

    #[tokio::test]
    async fn callback_url_swap_and_wrong_owner_route_are_rejected_at_dispatch() {
        let db = crate::test_utils::connect_transaction_test_database("wa_callback_swap").await;
        seed_bot(&db, "bot", "owner", "whatsapp").await;
        let key = make_api_key("agent", "owner", Some("https://agent.test/original"));
        db.collection::<ApiKey>(API_KEYS)
            .insert_one(&key)
            .await
            .unwrap();
        let route = create_conversation(
            &db,
            "owner",
            Some("bot"),
            "whatsapp",
            "123",
            "private",
            None,
            "agent",
            false,
            false,
        )
        .await
        .unwrap();
        let resolved = resolve_agent(&db, "bot", "123", None, "owner")
            .await
            .unwrap()
            .unwrap();
        db.collection::<ApiKey>(API_KEYS)
            .update_one(
                doc! {"_id":"agent"},
                doc! {"$set":{"callback_url":"https://agent.test/replaced"}},
            )
            .await
            .unwrap();
        assert!(matches!(
            load_callback_key(&db, &resolved, "owner").await,
            Err(AppError::Conflict(_))
        ));
        db.collection::<ChannelConversation>(COLLECTION_NAME)
            .update_one(
                doc! {"_id":route.id},
                doc! {"$set":{"user_id":"another-owner"}},
            )
            .await
            .unwrap();
        assert!(
            resolve_agent(&db, "bot", "123", None, "owner")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn broken_route_allows_permission_reductions_without_a_usable_key() {
        let db = crate::test_utils::connect_transaction_test_database("wa_route_reductions").await;
        for missing in [false, true] {
            let owner = uuid::Uuid::new_v4().to_string();
            let bot = uuid::Uuid::new_v4().to_string();
            seed_bot(&db, &bot, &owner, "whatsapp").await;
            let key = make_api_key(
                &uuid::Uuid::new_v4().to_string(),
                &owner,
                Some("https://agent.test/callback"),
            );
            db.collection::<ApiKey>(API_KEYS)
                .insert_one(&key)
                .await
                .unwrap();
            let route = create_conversation(
                &db,
                &owner,
                Some(&bot),
                "whatsapp",
                "123",
                "private",
                None,
                &key.id,
                true,
                true,
            )
            .await
            .unwrap();
            if missing {
                db.collection::<ApiKey>(API_KEYS)
                    .delete_one(doc! {"_id": &key.id})
                    .await
                    .unwrap();
            } else {
                db.collection::<ApiKey>(API_KEYS).update_one(doc! {"_id": &key.id}, doc! {"$set": {"expires_at": bson::DateTime::from_chrono(Utc::now()-chrono::Duration::seconds(1))}}).await.unwrap();
            }
            let narrowed =
                update_conversation(&db, &route.id, &owner, None, None, None, Some(false))
                    .await
                    .expect("turning off proactive sends must remain available");
            assert!(!narrowed.allow_agent_initiated);
            assert!(narrowed.is_active);
            let narrowed =
                update_conversation(&db, &route.id, &owner, None, Some(false), None, None)
                    .await
                    .expect("removing the default must remain available");
            assert!(!narrowed.default_agent);
            assert!(
                update_conversation(&db, &route.id, &owner, None, Some(true), None, None)
                    .await
                    .is_err()
            );
            assert!(
                update_conversation(&db, &route.id, &owner, None, None, None, Some(true))
                    .await
                    .is_err()
            );
            assert!(
                update_conversation(
                    &db,
                    &route.id,
                    &owner,
                    Some(&key.id),
                    None,
                    Some(false),
                    None
                )
                .await
                .is_err()
            );
            let disabled = update_conversation(
                &db,
                &route.id,
                &owner,
                None,
                Some(false),
                Some(false),
                Some(false),
            )
            .await
            .unwrap();
            assert!(!disabled.is_active);
            assert!(
                update_conversation(&db, &route.id, &owner, None, None, Some(true), None)
                    .await
                    .is_err()
            );
        }
    }
}
