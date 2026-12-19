//! One connection lifecycle for relay, gateway and restoration entry points.
use crate::models::nyxbot_gateway_release::ReleaseReason;
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        channel_bot::ChannelBot,
        nyxbot_channel::{COLLECTION_NAME as CHANNELS, NyxbotChannel},
    },
    services::{
        assistant_nyxagent::{bot_display_label, bot_key_name},
        channel_platform::canonical_platform,
        channel_routing_service, feature_flag_service, key_service,
        nyxbot_channel_key as channel_key,
        nyxbot_channel_setup_service::{
            accessible_bot, audit, link, load_channel, org_access_with, release_org_channel,
        },
        nyxbot_gateway_release_service as releases,
        nyxbot_gateway_service::{GatewayResponse, gateway_base},
        org_channel_service::OrgAccess,
    },
};
use chrono::Utc;
use mongodb::bson::{self, doc};
use serde_json::{Value, json};
use uuid::Uuid;
use zeroize::Zeroizing;

fn bot_owner(row: &NyxbotChannel) -> &str {
    row.bot_owner_id.as_deref().unwrap_or(&row.user_id)
}
fn sha256_hex(value: impl AsRef<[u8]>) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(value.as_ref()))
}
fn new_link_code() -> Zeroizing<String> {
    crate::services::assistant_wake_service::watch::new_link_code()
}
async fn active_for_bot(
    state: &AppState,
    owner: &str,
    bot: &str,
) -> AppResult<Option<NyxbotChannel>> {
    crate::services::nyxbot_channel_query_service::active_for_bot(&state.db, owner, bot).await
}

#[cfg(test)]
pub(crate) struct ConnectInsertGate {
    pub(crate) bot_id: String,
    pub(crate) arrived: std::sync::Arc<tokio::sync::Barrier>,
    pub(crate) release: std::sync::Arc<tokio::sync::Notify>,
}
#[cfg(test)]
tokio::task_local! {
    pub(crate) static CONNECT_INSERT_GATE: std::sync::Arc<ConnectInsertGate>;
}
#[cfg(test)]
tokio::task_local! {
    pub(crate) static RESTORE_CONNECT_FAIL_STAGE: u8;
}

#[cfg(test)]
pub(crate) const RESTORE_FAIL_ROUTE: u8 = 1;
#[cfg(test)]
pub(crate) const RESTORE_FAIL_ACTIVATION: u8 = 2;
#[cfg(test)]
pub(crate) const META_ACTIVATION_ACK_LOST: u8 = 3;

pub(crate) struct ConnectionRequest<'a> {
    pub owner: &'a str,
    pub source_conversation_id: Option<&'a str>,
    pub bot_id: &'a str,
    pub agent: &'a crate::models::assistant_agent::AssistantAgent,
    pub allow_existing: bool,
    pub restoration: bool,
    pub restoration_claim_id: Option<&'a str>,
    pub repair_channel: Option<&'a NyxbotChannel>,
}

/// Legacy gateway effects are supplied by the existing transport implementation.
/// The service owns connection policy, transactions and lifecycle for every path.
#[async_trait::async_trait]
#[allow(
    clippy::double_must_use,
    reason = "async_trait adds must_use to its generated boxed futures"
)]
pub(crate) trait ConnectionTransport: Send + Sync {
    async fn connect_gateway(
        &self,
        state: &AppState,
        row: &NyxbotChannel,
        bot: &ChannelBot,
        agent_key: &str,
        route_key: &str,
    ) -> Result<String, &'static str>;
    async fn fall_back_to_direct(
        &self,
        state: &AppState,
        row: &NyxbotChannel,
        bot: &ChannelBot,
        callback: &str,
    ) -> Result<String, &'static str>;
    async fn sync_gateway_groups(
        &self,
        state: &AppState,
        row: &NyxbotChannel,
        force: bool,
    ) -> AppResult<Option<&'static str>>;
}

/// Meta has no gateway transport. Its direct path still uses the shared
/// connection orchestration, including all live authority and continuity gates.
pub(crate) struct RelayConnection;
#[async_trait::async_trait]
impl ConnectionTransport for RelayConnection {
    async fn connect_gateway(
        &self,
        _: &AppState,
        _: &NyxbotChannel,
        _: &ChannelBot,
        _: &str,
        _: &str,
    ) -> Result<String, &'static str> {
        Err("gateway_configuration_required")
    }
    async fn fall_back_to_direct(
        &self,
        _: &AppState,
        _: &NyxbotChannel,
        _: &ChannelBot,
        _: &str,
    ) -> Result<String, &'static str> {
        Err("gateway_configuration_required")
    }
    async fn sync_gateway_groups(
        &self,
        _: &AppState,
        _: &NyxbotChannel,
        _: bool,
    ) -> AppResult<Option<&'static str>> {
        Ok(None)
    }
}

pub struct LinkInstructions {
    pub code: Zeroizing<String>,
    pub url: Option<String>,
    pub expires_at: chrono::DateTime<Utc>,
}

/// The linking person's gateway rollout flag; Telegram always uses the gateway.
pub(crate) fn gateway_flag(platform: &str) -> Option<&'static str> {
    let platform = canonical_platform(platform);
    feature_flag_service::NYXBOT_GATEWAY_FLAGS
        .iter()
        .find(|(listed, _)| *listed == platform)
        .map(|(_, flag)| *flag)
}

pub(crate) async fn gateway_enabled(
    state: &AppState,
    owner: &str,
    platform: &str,
) -> AppResult<bool> {
    if canonical_platform(platform) == "telegram" {
        return Ok(true);
    }
    match gateway_flag(platform) {
        Some(flag) => feature_flag_service::personal_flag_enabled(&state.db, owner, flag).await,
        None => Ok(false),
    }
}

pub(crate) fn link_url(row: &NyxbotChannel, code: &str) -> Option<String> {
    match (row.platform.as_str(), row.bot_username.as_deref()) {
        ("telegram", Some(username)) if !username.is_empty() => {
            Some(format!("https://t.me/{username}?start={code}"))
        }
        _ => None,
    }
}

/// Owner-verified senders from NyxID's own Telegram notification link.
pub(crate) async fn known_owner_senders(
    state: &AppState,
    owner: &str,
    platform: &str,
    bot_id: &str,
) -> Vec<String> {
    if platform != "telegram" {
        return Vec::new();
    }
    let mut ids: Vec<String> = state
        .db
        .collection::<crate::models::notification_channel::NotificationChannel>(
            crate::models::notification_channel::COLLECTION_NAME,
        )
        .find_one(doc! {"user_id": owner})
        .await
        .ok()
        .flatten()
        .and_then(|row| row.telegram_chat_id)
        .map(|id| vec![id.to_string()])
        .unwrap_or_default();
    if let Some(creator) = bot_creator(state, owner, bot_id).await
        && !ids.contains(&creator)
    {
        ids.push(creator);
    }
    ids
}

/// The Telegram account that created this bot through NyxID's in-Telegram
/// bot creation, when `owner` started that creation and bound that account
/// with their own setup challenge (`start_update_id`, set only by the
/// challenge's `/start`): Telegram confirmed the account created the bot, for
/// this NyxID account. It is the owner's own account, as surely as one that
/// opened the owner-verification link. A bot claimed with a code is not: the
/// code is transferable, and its creator is someone else.
pub(crate) async fn bot_creator(state: &AppState, owner: &str, bot_id: &str) -> Option<String> {
    use crate::models::telegram_bot_request::COLLECTION_NAME as REQUESTS;
    state
        .db
        .collection::<bson::Document>(REQUESTS)
        .find_one(doc! {"_id": bot_id, "actor_user_id": owner,
        "status": {"$in": ["provisioning", "connected"]},
        "start_update_id": {"$ne": null}})
        .projection(doc! {"telegram_user_id": 1})
        .await
        .ok()
        .flatten()
        .and_then(|request| request.get_i64("telegram_user_id").ok())
        .map(|id| id.to_string())
}

/// The linking person's gateway provider/event-tool key. Provider authentication
/// binds its personal owner to NyxbotChannel.user_id, including for org bots.
/// Channel management uses the separate creator_bearer, never this API key.
pub(crate) async fn create_gateway_agent_key(
    state: &AppState,
    owner: &str,
    label: &str,
) -> AppResult<key_service::CreatedApiKey> {
    key_service::create_api_key(
        &state.db,
        owner,
        &bot_key_name("NyxBot gateway agent", label),
        "read proxy",
        crate::services::api_key_validation::NewKeyExpiry::NeverExpires(
            crate::services::api_key_validation::NonExpiringReason::ManagedNyxbot,
        ),
        Some("Authenticates the Agent Event Gateway to NyxBot. Managed by NyxBot."),
        Some(&[]),
        Some(&[]),
        Some(false),
        Some(false),
        Some(false),
        None,
        None,
        Some("generic"),
        None,
    )
    .await
}

pub(crate) async fn record_setup_diagnostic(
    state: &AppState,
    row: &NyxbotChannel,
    release: Option<&str>,
    operation: &str,
    response: Option<&GatewayResponse>,
) -> AppResult<()> {
    let Some(diagnostic) =
        crate::services::channel_bot_health::nyxbot::SetupDiagnostic::new(operation, response)
    else {
        return Ok(());
    };
    let result = state.db.collection::<bson::Document>(CHANNELS).update_one(
        doc! {"_id":&row.id,"user_id":&row.user_id,"status":"pending","route_api_key_id":&row.route_api_key_id,"gateway_setup_release_id":release},
        doc! {"$set":{"setup_diagnostic":bson::to_bson(&diagnostic).map_err(|_|AppError::Internal("Channel diagnostic encoding failed".into()))?}},
    ).await?;
    if result.matched_count == 1 {
        audit(
            state,
            &row.user_id,
            "nyxbot_gateway_setup_observed",
            json!({"channel_agent_id":row.id,"diagnostic":diagnostic}),
        )
        .await;
    }
    Ok(())
}

pub(crate) fn gateway_diagnostic_audit(mut details: Value, row: &NyxbotChannel) -> Value {
    details["transport"] = json!(row.transport);
    if let Some(code) = &row.gateway_native_activation {
        details["gateway_native_activation"] = json!(code);
    }
    if let Some(code) = &row.gateway_native_activation_detail {
        details["gateway_native_activation_detail"] = json!(code);
    }
    if let Some(operation) = &row.gateway_native_activation_operation {
        details["gateway_native_activation_operation"] = json!(operation);
    }
    details
}

pub(crate) async fn connect_direct(
    state: &AppState,
    row: &NyxbotChannel,
    bot: &ChannelBot,
) -> Result<String, &'static str> {
    channel_routing_service::create_conversation(
        &state.db,
        bot_owner(row),
        Some(&bot.id),
        &bot.platform,
        "*",
        "private",
        None,
        &row.route_api_key_id,
        true,
        false,
    )
    .await
    .map(|route| route.id)
    .map_err(|_| "route_create_failed")
}

pub(crate) async fn retire_transfer_assignment(
    state: &AppState,
    session: &mut mongodb::ClientSession,
    old: &NyxbotChannel,
) -> AppResult<Vec<String>> {
    let db = &state.db;
    let releases = releases::retire_for_transfer(state, old, session).await?;
    releases::retire_keys_in_session(db, old, session).await?;
    super::channel_thread_follow_service::suspend_in_session(
        db,
        &old.user_id,
        &old.id,
        "disconnected",
        session,
    )
    .await?;
    db.collection::<bson::Document>(crate::models::assistant_notification::COLLECTION_NAME)
        .delete_many(doc! {"source.channel_id":&old.id})
        .session(&mut *session)
        .await?;
    db.collection::<bson::Document>(crate::models::execution_permission_channel::COLLECTION_NAME)
        .delete_many(doc! {"task.channel_source.channel_id":&old.id})
        .session(&mut *session)
        .await?;
    let now = Utc::now();
    if db.collection::<bson::Document>(CHANNELS).update_one(doc!{"_id":&old.id,"status":&old.status,"agent_id":&old.agent_id,"user_id":&old.user_id,"channel_bot_id":&old.channel_bot_id},
        doc!{"$set":{"status":"disconnected","updated_at":bson::DateTime::from_chrono(now)},"$inc":{"execution_policy_revision":1_i64,"notification_epoch":1_i64},
        "$unset":{"agent_key_ciphertext":"",channel_key::VERSION_PATH:"","pending_agent_api_key_id":"","pending_route_api_key_id":"","gateway_setup_release_id":"","link_code_hash":"","link_code_expires_at":""}}).session(&mut *session).await?.matched_count!=1 {
        return Err(AppError::Conflict("Channel assignment changed".into()))
    }
    Ok(releases)
}

pub(crate) async fn stage_transfer(
    state: &AppState,
    session: &mut mongodb::ClientSession,
    old: &NyxbotChannel,
    owner: &str,
    agent: &crate::models::assistant_agent::AssistantAgent,
    org_binding: Option<crate::models::org_channel::Binding>,
    move_bot: bool,
) -> AppResult<()> {
    let db = &state.db;
    let releases = retire_transfer_assignment(state, session, old).await?;
    if !move_bot {
        return Ok(());
    }
    let now = Utc::now();
    let bot_owner_id = agent.user_id.clone();
    let bot = db
        .collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
        .find_one(doc! {"_id":&old.channel_bot_id,"user_id":&bot_owner_id,"is_active":true})
        .session(&mut *session)
        .await?
        .ok_or_else(|| AppError::Conflict("Bot owner changed".into()))?;
    if org_binding.as_ref().map(|b| b.org_id.as_str())
        != (owner != agent.user_id).then_some(agent.user_id.as_str())
    {
        return Err(AppError::Conflict(
            "Channel assignment authority changed".into(),
        ));
    }
    let id = Uuid::new_v4().to_string();
    let label = bot.label.clone();
    let platform = bot.platform.clone();
    let gateway = old.transport == "gateway";
    let row = NyxbotChannel {
        notification_epoch: 0,
        execution_policy_revision: 0,
        org_specialist: org_binding.clone(),
        gateway_source: None,
        gateway_native_phase: None,
        gateway_native_activation: None,
        gateway_native_activation_detail: None,
        gateway_native_activation_operation: None,
        gateway_native_delivery: None,
        gateway_intake: None,
        gateway_discord_connection: None,
        gateway_discord_attempt: None,
        gateway_bot_mentions: Default::default(),
        gateway_threads: Default::default(),
        follow_capacity_revision: 0,
        follow_binding_generation: 0,
        id: id.clone(),
        user_id: owner.into(),
        channel_bot_id: bot.id.clone(),
        bot_owner_id: (bot_owner_id != owner).then(|| bot_owner_id.clone()),
        platform: platform.clone(),
        bot_label: label.clone(),
        bot_username: Some(bot.platform_bot_username.clone()).filter(|name| !name.is_empty()),
        transport: if gateway { "gateway" } else { "direct" }.into(),
        status: "failed".into(),
        last_error: Some("transfer_relink_pending".into()),
        route_api_key_id: String::new(),
        route_id: None,
        agent_api_key_id: None,
        secret_context_versions: Default::default(),
        agent_key_ciphertext: None,
        gateway_channel_id: None,
        gateway_record_id: None,
        gateway_setup_release_id: None,
        continuity_from_channel_id: None,
        continuity_to_channel_id: None,
        continuity_restored_at: None,
        gateway_version: None,
        gateway_no_progress: false,
        binding_id: None,
        gateway_groups: None,
        gateway_groups_retry_at: None,
        gateway_bot_id: None,
        gateway_attempted_at: None,
        relay_attempted_at: None,
        gateway_fallback_at: None,
        pending_agent_api_key_id: None,
        pending_route_api_key_id: None,
        owner_sender_ids: Vec::new(),
        link_code_hash: None,
        link_code_expires_at: None,
        source_conversation_id: None,
        agent_id: Some(agent.id.clone()),
        private_chats: org_binding.as_ref().map(|binding| {
            if binding.guests.enabled {
                "everyone"
            } else {
                "owner"
            }
            .to_owned()
        }),
        private_chat_posts: None,
        listen_only: None,
        delivery_status: None,
        delivery_error: None,
        delivery_failed_at: None,
        delivery_seen_at: None,
        delivery_checked_at: None,
        delivery_notified_at: None,
        org_restore_next_attempt_at: None,
        org_restore_attempts: 0,
        org_restore_rule_version: 0,
        org_restore_last_reason: None,
        org_restore_claim_id: None,
        org_restore_lease_until: None,
        org_restored_at: None,
        created_at: now,
        updated_at: now,
    };
    let mut record = bson::to_document(&row)
        .map_err(|_| AppError::Internal("Channel encoding failed".into()))?;
    record.insert("bot_ownership_version", bot.ownership_version);
    record.insert("transfer_releases", releases);
    record.insert("transfer_retry_at", bson::DateTime::now());
    db.collection::<bson::Document>(CHANNELS)
        .insert_one(record)
        .session(session)
        .await?;
    Ok(())
}

const RELINK_PENDING: &str = "transfer_relink_pending";

async fn try_relink(
    state: &AppState,
    raw: bson::Document,
    claim: &str,
    effects: &dyn ConnectionTransport,
) -> Result<(), &'static str> {
    let generation = raw
        .get_i64("bot_ownership_version")
        .map_err(|_| "invalid_generation")?;
    let ids = raw
        .get_array("transfer_releases")
        .map_err(|_| "invalid_release_proof")?
        .iter()
        .map(|id| {
            id.as_str()
                .map(str::to_owned)
                .ok_or("invalid_release_proof")
        })
        .collect::<Result<Vec<_>, _>>()?;
    let staged: NyxbotChannel = bson::from_document(raw).map_err(|_| "invalid_assignment")?;
    let agent_id = staged.agent_id.as_deref().ok_or("invalid_assignment")?;
    let agent = state
        .db
        .collection::<crate::models::assistant_agent::AssistantAgent>(
            crate::models::assistant_agent::COLLECTION_NAME,
        )
        .find_one(doc! {"_id":agent_id,"destroyed_at":null,"kind":"specialist"})
        .await
        .map_err(|_| "storage_unavailable")?
        .ok_or("agent_unavailable")?;
    if state.db.collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
        .find_one(doc!{"_id":&staged.channel_bot_id,"user_id":&agent.user_id,"is_active":true,"ownership_version":generation})
        .await.map_err(|_|"storage_unavailable")?.is_none() {
        return Err("ownership_changed");
    }
    if !ids.is_empty() && !releases::try_inline(state, &ids).await {
        return Err("release_pending");
    }
    if super::channel_adapters::meta::is_meta(&staged.platform) {
        return Err("provider_reconnect_required");
    }
    let request = ConnectionRequest {
        owner: &staged.user_id,
        bot_id: &staged.channel_bot_id,
        agent: &agent,
        source_conversation_id: None,
        allow_existing: false,
        restoration: false,
        restoration_claim_id: None,
        repair_channel: None,
    };
    Box::pin(connect_inner(
        state,
        request,
        effects,
        Some((&staged.id, generation, claim)),
    ))
    .await
    .map(|_| ())
    .map_err(|error| match error {
        AppError::Conflict(_) => "assignment_conflict",
        AppError::Forbidden(_) => "access_unavailable",
        AppError::SecurityReadinessUnavailable => "readiness_unavailable",
        AppError::DatabaseError(_) => "storage_unavailable",
        _ => "setup_failed",
    })
}

async fn relink_one(
    state: &AppState,
    id: &str,
    background: bool,
    effects: &dyn ConnectionTransport,
) -> AppResult<()> {
    let rows = state.db.collection::<bson::Document>(CHANNELS);
    let claim = Uuid::new_v4().to_string();
    let now = bson::DateTime::now();
    let mut filter = doc! {"_id":id,"status":"failed","last_error":RELINK_PENDING,
    "$or":[{"transfer_claim_until":null},{"transfer_claim_until":{"$lte":now}}]};
    if background {
        filter.insert("transfer_retry_at", doc! {"$lte":now});
    }
    let Some(row) = rows
        .find_one_and_update(
            filter,
            doc! {"$set":{"transfer_claim":&claim,
            "transfer_claim_until":bson::DateTime::from_millis(now.timestamp_millis()+120_000)},
            "$inc":{"transfer_attempts":1_i64}},
        )
        .return_document(mongodb::options::ReturnDocument::After)
        .await?
    else {
        return Ok(());
    };
    let attempts = row.get_i64("transfer_attempts").unwrap_or(8);
    if let Err(code) = Box::pin(try_relink(state, row, &claim, effects)).await {
        let mut set = doc! {"transfer_failure":code};
        let mut unset = doc! {"transfer_claim":"","transfer_claim_until":""};
        if attempts >= 8
            || matches!(
                code,
                "provider_reconnect_required"
                    | "ownership_changed"
                    | "invalid_assignment"
                    | "invalid_generation"
                    | "invalid_release_proof"
                    | "agent_unavailable"
            )
        {
            unset.insert("transfer_retry_at", "");
        } else {
            let delay = 30_000_i64 << (attempts - 1).clamp(0, 5);
            set.insert(
                "transfer_retry_at",
                bson::DateTime::from_millis(bson::DateTime::now().timestamp_millis() + delay),
            );
        }
        rows.update_one(
            doc! {"_id":id,"status":"failed","last_error":RELINK_PENDING,"transfer_claim":&claim},
            doc! {"$set":set,"$unset":unset},
        )
        .await?;
    }
    Ok(())
}

async fn relink_rows(
    state: &AppState,
    filter: bson::Document,
    background: bool,
    effects: &dyn ConnectionTransport,
) -> AppResult<()> {
    let mut rows = state
        .db
        .collection::<bson::Document>(CHANNELS)
        .find(filter)
        .projection(doc! {"_id":1})
        .sort(doc! {"transfer_retry_at":1,"_id":1})
        .limit(if background { 4 } else { 0 })
        .await?;
    while rows.advance().await? {
        let row = rows.deserialize_current()?;
        let Ok(id) = row.get_str("_id") else { continue };
        let _admission = if background {
            let Some(work) = state.shutdown.background() else {
                break;
            };
            Some(work)
        } else {
            None
        };
        if Box::pin(relink_one(state, id, background, effects))
            .await
            .is_err()
        {
            tracing::warn!("Specialist channel retry deferred");
        }
    }
    Ok(())
}

pub(crate) async fn retry_transfers(
    state: &AppState,
    effects: &dyn ConnectionTransport,
) -> AppResult<()> {
    relink_rows(
        state,
        doc! {"status":"failed","last_error":RELINK_PENDING,
        "transfer_retry_at":{"$lte":bson::DateTime::now()}},
        true,
        effects,
    )
    .await
}

pub(crate) async fn resume_transfer(
    state: &AppState,
    agent_id: &str,
    owner: &str,
    effects: &dyn ConnectionTransport,
) -> AppResult<bool> {
    relink_rows(
        state,
        doc! {"agent_id":agent_id,"user_id":owner,"status":"failed","last_error":RELINK_PENDING},
        false,
        effects,
    )
    .await?;
    // A concurrent request may have adopted the staged row. Only persistent
    // unfinished assignments count, regardless of which request won the claim.
    let rows = state.db.collection::<bson::Document>(CHANNELS);
    for attempt in 0..=20 {
        let Some(row) = rows
            .find_one(
                doc! {"agent_id":agent_id,"user_id":owner,"status":{"$in":["failed","pending"]}},
            )
            .projection(doc! {"transfer_claim":1,"status":1})
            .await?
        else {
            return Ok(false);
        };
        if attempt == 20
            || (row.get_str("status") == Ok("failed") && !row.contains_key("transfer_claim"))
        {
            return Ok(true);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Ok(true)
}

pub(crate) async fn connect(
    state: &AppState,
    request: ConnectionRequest<'_>,
    effects: &dyn ConnectionTransport,
) -> AppResult<(NyxbotChannel, LinkInstructions)> {
    connect_inner(state, request, effects, None).await
}

async fn connect_inner(
    state: &AppState,
    request: ConnectionRequest<'_>,
    effects: &dyn ConnectionTransport,
    transfer: Option<(&str, i64, &str)>,
) -> AppResult<(NyxbotChannel, LinkInstructions)> {
    let ConnectionRequest {
        owner,
        source_conversation_id,
        bot_id,
        agent,
        allow_existing,
        restoration,
        restoration_claim_id,
        repair_channel,
    } = request;

    crate::services::org_channel_service::require_target(&state.db, owner, agent).await?;
    if agent.destroyed_at.is_some() {
        return Err(AppError::Conflict("That agent was destroyed".into()));
    }
    let bot: ChannelBot = accessible_bot(state, owner, bot_id).await?;
    // Every NyxBot entry point uses the same direct Meta policy, including
    // ordinary Connect, assistant tools and organization restoration.
    let guarded_default = super::channel_adapters::meta::is_meta(&bot.platform);
    let org_binding =
        crate::services::org_channel_service::link_target(&state.db, owner, &bot, agent).await?;
    crate::services::platform_bot_authority::require_personal_routes(&state.db, &bot.id).await?;
    // An org bot's route and route key belong to the org.
    let bot_owner_id = bot.user_id.clone();
    if !bot.is_active {
        return Err(AppError::ValidationError(
            "That channel bot is not active".into(),
        ));
    }
    // Owners verified on a connection being rebuilt stay verified: the bot
    // and their chat-app account are the same.
    let mut rebuilt_from = None;
    let existing = if let Some(expected) = repair_channel {
        let current = load_channel(state, owner, &expected.id).await?;
        if current.channel_bot_id != bot.id
            || current.execution_policy_revision != expected.execution_policy_revision
            || current.route_api_key_id != expected.route_api_key_id
            || current.status != expected.status
        {
            return Err(AppError::Conflict(
                "Channel assignment changed during repair".into(),
            ));
        }
        Some(current)
    } else {
        active_for_bot(state, owner, &bot.id).await?
    };
    if let Some(existing) = existing {
        if !allow_existing {
            return Err(AppError::Conflict(
                "This bot already has a selected agent".into(),
            ));
        }
        let reusable = if guarded_default {
            super::nyxbot_channel_query_service::reusable_meta(
                &state.db,
                owner,
                &bot_owner_id,
                &existing,
                &state.config.base_url,
            )
            .await?
        } else {
            super::nyxbot_channel_query_service::reusable(
                &state.db,
                owner,
                &bot_owner_id,
                &existing,
            )
            .await?
        };
        if reusable {
            if repair_channel.is_some() {
                return Err(AppError::Conflict(
                    "Channel repair already completed; check the current assignment".into(),
                ));
            }
            #[cfg(test)]
            if guarded_default {
                super::durable_wake_tests::after("meta_reuse_before_link").await;
            }
            let code = new_link_code();
            let hash = sha256_hex(code.as_bytes());
            let existing = if guarded_default && existing.transport == "direct" {
                let changed = existing.agent_id.as_deref() != Some(agent.id.as_str())
                    && !(existing.agent_id.is_none() && agent.is_nyxbot());
                let (current, _) = super::nyxbot_channel_setup_service::mutate_meta_assignment(
                    state,
                    owner,
                    &existing,
                    Some(agent),
                    None,
                    Some((&hash, agent.is_nyxbot())),
                )
                .await?;
                if changed {
                    super::nyxbot_channel_setup_service::after_link(state, owner, &current, agent)
                        .await;
                }
                #[cfg(test)]
                super::durable_wake_tests::after("meta_reuse_after_commit").await;
                current
            } else {
                link(state, owner, &existing.id, agent).await?;
                crate::services::nyxbot_channel_continuity_service::restore_existing(
                    &state.db,
                    &existing.id,
                    owner,
                    agent.is_nyxbot(),
                    &hash,
                    None,
                )
                .await?;
                load_channel(state, owner, &existing.id).await?
            };
            let link = LinkInstructions {
                url: link_url(&existing, &code),
                code,
                expires_at: existing
                    .link_code_expires_at
                    .ok_or_else(|| AppError::Internal("Owner link unavailable".into()))?,
            };
            return Ok((existing, link));
        }
        // A half-created or broken connection (e.g. a key was deleted) is
        // released first, then rebuilt from scratch.
        rebuilt_from = Some(existing.clone());
        #[cfg(test)]
        super::durable_wake_tests::after("channel_repair_before_retirement").await;
        let callback = (guarded_default && existing.transport == "direct").then(|| {
            super::nyxbot_channel_query_service::direct_callback(
                &state.config.base_url,
                &existing.id,
            )
        });
        super::nyxbot_channel_setup_service::disconnect_for_repair(
            state,
            owner,
            &existing,
            callback.as_deref(),
        )
        .await?;
    }
    // Never silently replace another agent's default route.
    let routes =
        channel_routing_service::list_conversations(&state.db, &bot_owner_id, Some(&bot.id))
            .await?;
    if routes
        .iter()
        .any(|route| route.default_agent && route.is_active)
    {
        return Err(AppError::Conflict(
            "This bot already routes to another agent. Remove that route first \
            (nyxid__delete_channel_route), then connect NyxBot."
                .into(),
        ));
    }
    let platform = canonical_platform(&bot.platform).to_owned();
    // The gateway creator/provider belongs to the linking person; the bot's
    // route remains owned by the org when this is an organization bot.
    // Platforms newly enabled for the gateway fall back to NyxID's relay when
    // the gateway cannot take them (Telegram keeps failing loudly).
    let wants_gateway = gateway_enabled(state, owner, &platform).await?;
    let may_fall_back = wants_gateway && platform != "telegram";
    let now = Utc::now();
    let id = Uuid::new_v4().to_string();
    let label = bot_display_label(&bot.label).unwrap_or_default();
    let direct_callback =
        super::nyxbot_channel_query_service::direct_callback(&state.config.base_url, &id);
    let mut preflight_error = None;
    let gateway_url = if wants_gateway {
        match gateway_base(state).await {
            Ok(url) => Some(url),
            Err(_) if may_fall_back => None,
            Err(error) => {
                preflight_error = Some(super::nyxbot_gateway_service::availability_code(&error));
                None
            }
        }
    } else {
        None
    };
    if platform == "telegram" && preflight_error.is_none() {
        releases::telegram_setup_preflight(state, &bot, owner).await?;
    }
    let gateway = gateway_url.is_some() || preflight_error.is_some();
    let callback = match gateway_url.as_deref() {
        Some(url) => format!("{url}/callbacks/pending"),
        None => direct_callback.clone(),
    };
    let route_key = if preflight_error.is_none() {
        Some(
            key_service::create_api_key(
                &state.db,
                &bot_owner_id,
                &bot_key_name("NyxBot channel route", &label),
                "read proxy",
                crate::services::api_key_validation::NewKeyExpiry::NeverExpires(
                    crate::services::api_key_validation::NonExpiringReason::ManagedNyxbot,
                ),
                Some("NyxBot channel route key. Managed by NyxBot; disconnect NyxBot to remove."),
                Some(&[]),
                Some(&[]),
                Some(false),
                Some(false),
                Some(false),
                None,
                None,
                Some("generic"),
                Some(&callback),
            )
            .await?,
        )
    } else {
        None
    };
    let mut agent_key_raw: Option<Zeroizing<String>> = None;
    let mut agent_key_id = None;
    let mut agent_key_ciphertext = None;
    if gateway && preflight_error.is_none() {
        let agent = create_gateway_agent_key(state, owner, &label).await?;
        agent_key_ciphertext = Some(
            channel_key::seal(
                &state.encryption_keys,
                &id,
                owner,
                &agent.id,
                &agent.full_key,
            )
            .await?,
        );
        agent_key_id = Some(agent.id.clone());
        agent_key_raw = Some(Zeroizing::new(agent.full_key));
    }
    let row = NyxbotChannel {
        notification_epoch: 0,
        execution_policy_revision: 0,
        org_specialist: org_binding.clone(),
        gateway_source: None,
        gateway_native_phase: None,
        gateway_native_activation: None,
        gateway_native_activation_detail: None,
        gateway_native_activation_operation: None,
        gateway_native_delivery: None,
        gateway_intake: None,
        gateway_discord_connection: None,
        gateway_discord_attempt: None,
        gateway_bot_mentions: Default::default(),
        gateway_threads: Default::default(),
        follow_capacity_revision: 0,
        follow_binding_generation: 0,
        id: id.clone(),
        user_id: owner.into(),
        channel_bot_id: bot.id.clone(),
        bot_owner_id: (bot_owner_id != owner).then(|| bot_owner_id.clone()),
        platform: platform.clone(),
        bot_label: label.clone(),
        bot_username: Some(bot.platform_bot_username.clone()).filter(|name| !name.is_empty()),
        transport: if gateway { "gateway" } else { "direct" }.into(),
        status: "pending".into(),
        last_error: None,
        route_api_key_id: route_key
            .as_ref()
            .map(|key| key.id.clone())
            .unwrap_or_default(),
        route_id: None,
        agent_api_key_id: agent_key_id.clone(),
        secret_context_versions: if agent_key_ciphertext.is_some()
            && state.encryption_keys.contextual_record_writes()
        {
            [(channel_key::FIELD.to_owned(), 3)].into()
        } else {
            Default::default()
        },
        agent_key_ciphertext,
        gateway_channel_id: None,
        gateway_record_id: None,
        gateway_setup_release_id: None,
        continuity_from_channel_id: None,
        continuity_to_channel_id: None,
        continuity_restored_at: None,
        gateway_version: None,
        gateway_no_progress: false,
        binding_id: None,
        gateway_groups: None,
        gateway_groups_retry_at: None,
        gateway_bot_id: None,
        gateway_attempted_at: may_fall_back.then_some(now),
        relay_attempted_at: None,
        gateway_fallback_at: (may_fall_back && !gateway).then_some(now),
        pending_agent_api_key_id: None,
        pending_route_api_key_id: None,
        owner_sender_ids: if transfer.is_some() || org_binding.is_some() {
            Vec::new()
        } else {
            known_owner_senders(state, owner, &platform, &bot.id).await
        },
        link_code_hash: None,
        link_code_expires_at: None,
        source_conversation_id: source_conversation_id.map(str::to_owned),
        agent_id: Some(agent.id.clone()),
        private_chats: org_binding.as_ref().map(|binding| {
            if binding.guests.enabled {
                "everyone"
            } else {
                "owner"
            }
            .to_owned()
        }),
        private_chat_posts: None,
        listen_only: None,
        delivery_status: None,
        delivery_error: None,
        delivery_failed_at: None,
        delivery_seen_at: None,
        delivery_checked_at: None,
        delivery_notified_at: None,
        org_restore_next_attempt_at: None,
        org_restore_attempts: 0,
        org_restore_rule_version: 0,
        org_restore_last_reason: None,
        org_restore_claim_id: restoration_claim_id.map(str::to_owned),
        org_restore_lease_until: None,
        org_restored_at: restoration.then_some(now),
        created_at: now,
        updated_at: now,
    };
    let db = state.db.clone();
    let inserted = row.clone();
    // An admin can link an organization bot to their personal specialist.
    let agent_owner = agent.user_id.clone();
    let personal_specialist = !agent.is_nyxbot() && agent.user_id == owner;
    let transfer =
        transfer.map(|(id, generation, claim)| (id.to_owned(), generation, claim.to_owned()));
    #[cfg(test)]
    if let Ok(gate) = CONNECT_INSERT_GATE.try_with(std::sync::Arc::clone)
        && gate.bot_id == inserted.channel_bot_id
    {
        gate.arrived.wait().await;
        gate.release.notified().await;
    }
    let mut session = db.client().start_session().await?;
    let saved = session
        .start_transaction()
        .and_run2(async move |session| {
            let result: AppResult<()> = async {
                let agent_id=inserted.agent_id.as_deref().ok_or_else(||AppError::Conflict("Missing agent".into()))?;
                if personal_specialist && db.collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME)
                    .update_one(doc!{"_id":agent_id,"user_id":&agent_owner,"destroyed_at":null},doc!{"$inc":{"channel_link_revision":1_i64}})
                    .session(&mut *session).await?.matched_count!=1{return Err(AppError::Conflict("Agent changed during connection".into()))}
                crate::services::platform_bot_authority::fence_personal_routes(
                    &db,
                    &inserted.channel_bot_id,
                    bot_owner(&inserted),
                    session,
                )
                .await?;
                // The bot write fence serializes concurrent connection creation.
                // Automatic completion may never replace an explicit connection.
                if db
                    .collection::<NyxbotChannel>(CHANNELS)
                    .find_one(doc! {"channel_bot_id":&inserted.channel_bot_id,
                    "status":{"$in":["pending","active"]}})
                    .session(&mut *session)
                    .await?
                    .is_some()
                {
                    return Err(AppError::Conflict(
                        "This bot already has a selected agent".into(),
                    ));
                }
                let mut document = bson::to_document(&inserted)
                    .map_err(|_| AppError::Internal("Channel encoding failed".into()))?;
                // Read the generation under the bot write fence in this same
                // transaction; preflight can predate an ownership round trip.
                let live = db
                    .collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
                    .find_one(doc! {"_id":&inserted.channel_bot_id,"user_id":bot_owner(&inserted)})
                    .session(&mut *session)
                    .await?
                    .ok_or_else(|| AppError::Forbidden("Bot authority changed".into()))?;
                if let Some((id,generation,claim))=&transfer
                    && (live.ownership_version!=*generation || db.collection::<bson::Document>(CHANNELS).update_one(
                        doc!{"_id":id,"agent_id":agent_id,"user_id":&inserted.user_id,"bot_ownership_version":generation,"status":"failed","last_error":RELINK_PENDING,"transfer_claim":claim,"transfer_claim_until":{"$gt":bson::DateTime::now()}},
                        doc!{"$set":{"status":"disconnected"},"$unset":{"transfer_releases":"","transfer_claim":"","transfer_claim_until":"","transfer_retry_at":"","transfer_failure":"","transfer_attempts":""}}).session(&mut *session).await?.matched_count!=1) {
                    return Err(AppError::Conflict("Transfer assignment changed".into()))
                }
                document.insert("bot_ownership_version", live.ownership_version);
                db.collection::<bson::Document>(CHANNELS)
                    .insert_one(document)
                    .session(&mut *session)
                    .await?;
                if inserted.org_specialist.is_some() {
                    crate::services::org_channel_service::fence_management(
                        &db,
                        session,
                        &inserted,
                        &inserted.user_id,
                    )
                    .await?;
                    if transfer.is_none(){
                        crate::services::org_channel_service::management::restore_in_session(
                            &db,session,&inserted,
                        ).await?;
                    }
                }
                Ok(())
            }
            .await;
            crate::services::api_key_mutation_service::transaction_result(result)
        })
        .await
        .map_err(crate::services::api_key_mutation_service::map_transaction_error);
    if let Err(error) = saved {
        if let Some(key) = &route_key {
            let _ = key_service::delete_api_key(&state.db, &bot_owner_id, &key.id).await;
        }
        if let Some(key) = &agent_key_id {
            let _ = key_service::delete_api_key(&state.db, owner, key).await;
        }
        return Err(error);
    }
    // Exercise the real restoration cleanup after the provisional row and route
    // key exist. The hook only fails; cleanup_org_restore_provisional owns the
    // rollback of the product state.
    #[cfg(test)]
    if restoration
        && RESTORE_CONNECT_FAIL_STAGE
            .try_with(|stage| *stage == RESTORE_FAIL_ROUTE)
            .unwrap_or(false)
    {
        return Err(AppError::ValidationError("route_creation_failed".into()));
    }
    let row = if org_binding.is_some() {
        load_channel(state, owner, &id).await?
    } else {
        row
    };
    let mut meta_route_error = None;
    let mut outcome = if let Some(code) = preflight_error {
        let operation = if code == "gateway_configuration_required" {
            "configuration"
        } else {
            "catalog_read"
        };
        record_setup_diagnostic(state, &row, None, operation, None).await?;
        Err(code)
    } else if gateway {
        effects
            .connect_gateway(
                state,
                &row,
                &bot,
                agent_key_raw
                    .as_deref()
                    .map(String::as_str)
                    .unwrap_or_default(),
                &route_key
                    .as_ref()
                    .ok_or_else(|| AppError::Internal("Route key missing".into()))?
                    .full_key,
            )
            .await
    } else if guarded_default {
        #[cfg(test)]
        super::durable_wake_tests::after("meta_default_before_insert").await;
        match channel_routing_service::create_meta_default(
            &state.db,
            bot_owner(&row),
            &bot.id,
            &bot.platform,
            &row.route_api_key_id,
            &direct_callback,
        )
        .await
        {
            Ok(route) => Ok(route.id),
            Err(error) => {
                meta_route_error = Some(error);
                Err("meta_route_creation_failed")
            }
        }
    } else {
        connect_direct(state, &row, &bot).await
    };
    // The gateway does not take this platform yet: NyxID's relay does.
    if may_fall_back
        && gateway
        && let Err(code) = outcome
    {
        tracing::info!(code, platform = %platform, "NyxBot channel stays on NyxID's relay");
        if platform == "discord" {
            state
                .db
                .collection::<NyxbotChannel>(CHANNELS)
                .update_one(
                    doc! {"_id":&row.id},
                    doc! {"$set":{"gateway_native_activation":code}},
                )
                .await?;
        }
        outcome = effects
            .fall_back_to_direct(state, &row, &bot, &direct_callback)
            .await;
    }
    if let Ok(route_id) = &outcome {
        match org_access_with(state, &row, None).await? {
            OrgAccess::Holds => {}
            OrgAccess::Lost => {
                let mut revoked = load_channel(state, owner, &id).await?;
                revoked.route_id = Some(route_id.clone());
                Box::pin(release_org_channel(state, &revoked)).await?;
                return Err(AppError::Forbidden("org_access_lost".into()));
            }
            OrgAccess::Unavailable => return Err(AppError::SecurityReadinessUnavailable),
        }
    }
    match outcome {
        Ok(route_id) => {
            let code = new_link_code();
            #[cfg(test)]
            if restoration
                && RESTORE_CONNECT_FAIL_STAGE
                    .try_with(|stage| *stage == RESTORE_FAIL_ACTIVATION)
                    .unwrap_or(false)
            {
                return Err(AppError::ValidationError("activation_failed".into()));
            }
            #[cfg(test)]
            if guarded_default {
                super::durable_wake_tests::after("meta_default_before_activation").await;
            }
            let activation = crate::services::nyxbot_channel_continuity_service::activate(
                &state.db,
                owner,
                &id,
                crate::services::nyxbot_channel_continuity_service::ActivationBinding {
                    route_id: &route_id,
                    predecessor_id: rebuilt_from.as_ref().map(|row| row.id.as_str()),
                    default_agent: agent.is_nyxbot(),
                    link_hash: &sha256_hex(code.as_bytes()),
                    expected_callback: guarded_default.then_some(direct_callback.as_str()),
                },
            )
            .await;
            #[cfg(test)]
            let activation = if guarded_default
                && activation.is_ok()
                && RESTORE_CONNECT_FAIL_STAGE
                    .try_with(|stage| *stage == META_ACTIVATION_ACK_LOST)
                    .unwrap_or(false)
            {
                super::durable_wake_tests::after("meta_activation_ack_lost").await;
                Err(AppError::Internal(
                    "Test activation acknowledgement lost".into(),
                ))
            } else {
                activation
            };
            let row = match activation {
                Ok(row) => row,
                Err(error) => {
                    // The commit may have succeeded. A failed reread leaves the
                    // durable reservation to recovery, never destructive rollback.
                    let current = load_channel(state, owner, &id).await?;
                    if current.status != "active"
                        || (!guarded_default
                            && current.link_code_hash.as_deref()
                                != Some(&sha256_hex(code.as_bytes())))
                    {
                        let ids = releases::retire_connection(
                            state,
                            &current,
                            ReleaseReason::SetupFailed,
                            "failed",
                            Some("setup_interrupted"),
                        )
                        .await?;
                        releases::try_inline(state, &ids).await;
                        return Err(error);
                    }
                    // Activation advances the policy revision once, plus once if it
                    // imports predecessor settings. A later relink can preserve the
                    // owner code, even when it switches away and back to this agent.
                    let restored = row.continuity_from_channel_id.is_none()
                        && current.continuity_from_channel_id.is_some();
                    if guarded_default
                        && (current.agent_id != row.agent_id
                            || current.route_id.as_deref() != Some(route_id.as_str())
                            || current.org_specialist != row.org_specialist
                            || (row.org_specialist.is_some()
                                && (current.private_chats != row.private_chats
                                    || current.private_chat_posts != row.private_chat_posts))
                            || current
                                .execution_policy_revision
                                .checked_sub(row.execution_policy_revision)
                                != Some(1 + i64::from(restored)))
                    {
                        return Err(AppError::Conflict("The inbox assignment changed after activation; check the current specialist".into()));
                    }
                    if current.link_code_hash.as_deref() != Some(&sha256_hex(code.as_bytes())) {
                        return Err(AppError::Conflict(
                            "Owner link was superseded; check the current assignment".into(),
                        ));
                    }
                    current
                }
            };
            let row = if guarded_default {
                row
            } else {
                load_channel(state, owner, &id).await?
            };
            #[cfg(test)]
            if guarded_default {
                super::durable_wake_tests::after("meta_new_connect_after_commit").await;
            }
            if !restoration {
                audit(
                    state,
                    owner,
                    "nyxbot_channel_connected",
                    gateway_diagnostic_audit(
                        json!({
                            "channel_agent_id": &id, "channel_bot_id": &bot.id,
                            "platform": &platform, "transport": &row.transport,
                        }),
                        &row,
                    ),
                )
                .await;
                if let Some(creator) = bot_creator(state, owner, &bot.id).await
                    && row.owner_sender_ids.contains(&creator)
                {
                    audit(
                        state,
                        owner,
                        "nyxbot_channel_owner_linked",
                        json!({"channel_agent_id": &id, "platform": &platform,
                            "method": "bot_creator"}),
                    )
                    .await;
                }
            }
            if let Some(code) = effects.sync_gateway_groups(state, &row, true).await? {
                tracing::warn!(code, "NyxBot gateway group admission not restored");
            }
            let row = if guarded_default {
                row
            } else {
                load_channel(state, owner, &id).await?
            };
            let link = LinkInstructions {
                url: link_url(&row, &code),
                code,
                expires_at: row
                    .link_code_expires_at
                    .ok_or_else(|| AppError::Internal("Owner link unavailable".into()))?,
            };
            Ok((row, link))
        }
        Err("org_access_unavailable" | "storage_unavailable") => {
            Err(AppError::SecurityReadinessUnavailable)
        }
        Err(code) => {
            let cleanup: AppResult<()> = async {
                let current = load_channel(state, owner, &id).await?;
                let ids = releases::retire_connection(
                    state,
                    &current,
                    ReleaseReason::SetupFailed,
                    "failed",
                    Some(code),
                )
                .await?;
                releases::try_inline(state, &ids).await;
                audit(
                    state,
                    owner,
                    "nyxbot_channel_connect_failed",
                    gateway_diagnostic_audit(
                        json!({
                            "channel_agent_id": &id, "platform": &platform, "error_code": code,
                        }),
                        &current,
                    ),
                )
                .await;
                Ok(())
            }
            .await;
            if let Some(error) = meta_route_error {
                if let Err(cleanup_error) = cleanup {
                    tracing::warn!(channel_id = %id, error = ?cleanup_error,
                        "Failed Meta setup remains pending cleanup");
                }
                return Err(error);
            }
            cleanup?;
            Err(AppError::ValidationError(match code {
                // Keep bounded codes through tool/watch callers. Their presentation
                // layer supplies guidance without parsing an error's prose.
                "gateway_provider_not_registered"
                | "gateway_rejected_request"
                | "gateway_not_authenticated"
                | "gateway_permission_required"
                | "gateway_configuration_required"
                | "gateway_unavailable" => code.into(),
                other => format!("Could not connect this bot. Try again. ({other})"),
            }))
        }
    }
}
