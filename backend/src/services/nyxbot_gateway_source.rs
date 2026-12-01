//! Native source extension point. Only verified identities are persisted;
//! credentials are assembled just before the authenticated management request.
use super::nyxbot_gateway_service as gateway;
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        channel_bot::ChannelBot,
        nyxbot_channel::{GatewaySource, NyxbotChannel},
    },
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

pub const READINESS: &str = "nyxbot:native-gateway-v1";
pub const DISCORD_INTENTS: u64 = 37_377;
pub const DISCORD_MESSAGE_CONTENT_REQUIRED: &str = "discord_message_content_intent_required";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IntentCheck {
    Enabled,
    Missing,
}

/// The application flags are transient evidence only. Neither flags nor the
/// credential leave this bounded Discord read.
pub(crate) async fn discord_application_intent(
    base: &str,
    token: &str,
    bot_id: &str,
) -> AppResult<IntentCheck> {
    let app = discord_read_at(base, token, "/applications/@me").await?;
    let identity_matches = match app.get("bot").filter(|bot| !bot.is_null()) {
        Some(bot) => {
            bot["id"].as_str() == Some(bot_id) && bot.get("bot").is_none_or(|value| value == true)
        }
        None => app["id"].as_str() == Some(bot_id),
    };
    let flags = app["flags"]
        .as_u64()
        .filter(|_| identity_matches)
        .ok_or(AppError::OAuthAuthorityUnavailable)?;
    Ok(if flags & ((1 << 18) | (1 << 19)) != 0 {
        IntentCheck::Enabled
    } else {
        IntentCheck::Missing
    })
}

/// The only unverified-owner recovery exception, shared by human retry and
/// the server sweep. It grants no sender or execution authority.
const INTENT_RETRY_FIELDS: [(&str, &str); 4] = [
    ("platform", "discord"),
    ("status", "active"),
    ("transport", "direct"),
    (
        "gateway_native_activation",
        DISCORD_MESSAGE_CONTENT_REQUIRED,
    ),
];

pub(crate) fn intent_retry_exception(row: &NyxbotChannel) -> bool {
    [
        row.platform.as_str(),
        row.status.as_str(),
        row.transport.as_str(),
        row.gateway_native_activation.as_deref().unwrap_or_default(),
    ]
    .into_iter()
    .zip(INTENT_RETRY_FIELDS)
    .all(|(actual, (_, expected))| actual == expected)
}

pub(crate) fn intent_retry_filter() -> bson::Document {
    INTENT_RETRY_FIELDS
        .into_iter()
        .map(|(key, value)| (key.to_owned(), bson::Bson::from(value)))
        .collect()
}
pub fn verified_bot_id(source: Option<&GatewaySource>) -> Option<&str> {
    match source {
        Some(GatewaySource::Discord { bot_id }) => Some(bot_id),
        None | Some(GatewaySource::WhatsApp { .. }) | Some(GatewaySource::Unsupported) => None,
    }
}
pub fn ready(row: &NyxbotChannel) -> bool {
    matches!(
        row.gateway_source,
        Some(GatewaySource::Discord { .. }) | Some(GatewaySource::WhatsApp { .. })
    ) && row.transport == "gateway"
        && row.status == "active"
        && row.gateway_native_phase.as_deref() == Some("ready")
        && row.gateway_setup_release_id.is_none()
        && row.pending_agent_api_key_id.is_none()
}

/// Select an eligible native source, discover its capability, verify credentials
/// against the platform identity, and return only that identity. Returning None
/// keeps the exact relay policy.
pub async fn select(
    state: &AppState,
    row: &NyxbotChannel,
    bot: &ChannelBot,
) -> AppResult<Option<GatewaySource>> {
    if row.platform == "whatsapp" {
        super::security_readiness_service::require_serving(&state.db, READINESS).await?;
        if bot.credential_source != "user" {
            return Err(AppError::ValidationError(
                "dedicated_byo_app_required".into(),
            ));
        }
        let base = gateway::gateway_base(state).await?;
        let creator = gateway::creator_bearer(state, &row.user_id)?;
        let caps = gateway::gateway_call_at_base(
            &base,
            reqwest::Method::GET,
            "/channel-capabilities",
            &creator,
            None,
            None,
        )
        .await?;
        if caps.status != 200 || !whatsapp_capable(&caps.body) {
            return Err(AppError::ValidationError(
                "native_whatsapp_unavailable".into(),
            ));
        }
        let config = super::whatsapp_native::load(&state.db, bot)
            .await?
            .ok_or_else(|| AppError::ValidationError("native_whatsapp_not_configured".into()))?;
        if super::whatsapp_native::activation_backoff_active(&config) {
            return Err(AppError::ValidationError(
                "native_whatsapp_activation_backoff".into(),
            ));
        }
        if !super::whatsapp_native::matches_bot(&config, bot) {
            return Err(AppError::ValidationError(
                "native_whatsapp_identity_changed".into(),
            ));
        }
        super::whatsapp_native::verify_platform_identity(
            &state.http_client,
            &state.encryption_keys,
            bot,
            &config,
        )
        .await?;
        super::whatsapp_native::source(&config, bot)?;
        return Ok(Some(GatewaySource::WhatsApp {
            app_id: config.meta_app_id,
            waba_id: config.waba_id,
            phone_number_id: config.phone_number_id,
        }));
    }
    if row.platform != "discord" {
        return Ok(None);
    }
    super::security_readiness_service::require_serving(&state.db, READINESS).await?;
    if !super::discord_gateway::transport::gateway_released(&state.db, &bot.id).await? {
        return Err(AppError::Conflict("gateway_native_draining".into()));
    }
    let base = gateway::gateway_base(state).await?;
    let creator = gateway::creator_bearer(state, &row.user_id)?;
    let caps = gateway::gateway_call_at_base(
        &base,
        reqwest::Method::GET,
        "/channel-capabilities",
        &creator,
        None,
        None,
    )
    .await?;
    if caps.status != 200 || !discord_capable(&caps.body) {
        return Err(AppError::ValidationError(
            "gateway_native_unavailable".into(),
        ));
    }
    let token = super::channel_bot_service::decrypt_bot_token(&state.encryption_keys, bot).await?;
    let identity = discord_read(bot, &token, "/users/@me").await?;
    if identity["id"].as_str() != Some(&bot.platform_bot_id)
        || identity["bot"] != true
        || !super::discord_gateway::valid_message_id(&bot.platform_bot_id)
    {
        return Err(AppError::Forbidden("gateway_bot_identity_mismatch".into()));
    }
    if discord_application_intent(&discord_base(bot), &token, &bot.platform_bot_id).await?
        == IntentCheck::Missing
    {
        return Err(AppError::ValidationError(
            DISCORD_MESSAGE_CONTENT_REQUIRED.into(),
        ));
    }
    Ok(Some(GatewaySource::Discord {
        bot_id: bot.platform_bot_id.clone(),
    }))
}
/// Local release fencing is not a refusal from the native gateway.
pub(crate) fn selection_error_code(error: AppError) -> &'static str {
    if matches!(error, AppError::Conflict(ref code) if code == "gateway_native_draining") {
        "gateway_native_draining"
    } else if matches!(error, AppError::ValidationError(ref code) if code == DISCORD_MESSAGE_CONTENT_REQUIRED)
    {
        DISCORD_MESSAGE_CONTENT_REQUIRED
    } else {
        "gateway_native_unavailable"
    }
}

pub fn discord_capable(caps: &Value) -> bool {
    let caps = &caps["relay_authoring"];
    caps["native_discord_writes_enabled"] == true
        && caps["native_discord_auto_activation_enabled"] == true
        && caps["multi_consumer_writes_enabled"] == true
}

pub fn whatsapp_capable(caps: &Value) -> bool {
    super::whatsapp_native::supported(caps)
}

/// Replace, never append: a native channel cannot retain a relay callback source.
pub fn apply_policy(row: &NyxbotChannel, policy: &mut Value) {
    if let Some(GatewaySource::Discord { bot_id }) = &row.gateway_source {
        // Local reply_mode/members/follow state is authoritative. Broad upstream
        // intake is needed for followed threads without fresh mentions.
        // Emit CMA's serialized shape (empty consumers/rules are omitted).
        // Disable textual routing directives: only Discord's structured mention
        // evidence and NyxID's own policy may address this single consumer.
        policy["routing"] = json!({"version":1,"default_consumer":{"name":"default","mentionable":false},
            "default_targets":["default"],"max_targets":1,"reply_label":"never",
            "addressing":{"mentions":false,"command":false,"event_field":false,"unknown_target_notice":false}});
        policy["sources"] = json!([{"type":"discord","bot_id":bot_id,"intents":DISCORD_INTENTS,
            "admission":{"type":"scoped","senders":{"type":"open"},"chats":{"type":"open"},"groups":"all"}}]);
        policy["reply"]
            .as_object_mut()
            .expect("policy reply")
            .remove("thread_contract");
    } else if let Some(GatewaySource::WhatsApp {
        app_id,
        waba_id,
        phone_number_id,
    }) = &row.gateway_source
    {
        policy["routing"] = json!({"version":1,"default_consumer":{"name":"default","mentionable":false,"non_human":true},
            "default_targets":["default"],"max_targets":1,"reply_label":"never",
            "addressing":{"mentions":false,"command":false,"event_field":false,"unknown_target_notice":false}});
        policy["sources"] = json!([{"type":"whatsapp","app_id":app_id,"waba_id":waba_id,
            "phone_number_id":phone_number_id,"admission":{"type":"all","groups":[]}}]);
        policy["reply"]
            .as_object_mut()
            .expect("policy reply")
            .remove("thread_contract");
    } else if row.gateway_source.is_some() {
        // A reader predating a new native source must not replace it with relay.
        policy["sources"] = json!([]);
    } else if matches!(row.platform.as_str(), "discord" | "whatsapp") {
        // Relay raw verification needs platform-specific raw callbacks which a
        // Discord MESSAGE_CREATE does not provide. Trusted normalized is CMA's
        // explicit legacy mode; it does not grant native addressing authority.
        policy["sources"][0]["trust_normalized"] = json!(true);
    }
}
pub async fn credentials(
    state: &AppState,
    row: &NyxbotChannel,
    bot: &ChannelBot,
    agent: &str,
    route: &str,
) -> AppResult<Value> {
    match &row.gateway_source {
        None => Ok(json!({"agent_key":agent,"channel_key":route})),
        Some(GatewaySource::Unsupported) => Err(AppError::OAuthAuthorityUnavailable),
        Some(GatewaySource::Discord { bot_id }) => {
            if bot_id != &bot.platform_bot_id {
                return Err(AppError::Forbidden("gateway_bot_identity_mismatch".into()));
            }
            let token =
                super::channel_bot_service::decrypt_bot_token(&state.encryption_keys, bot).await?;
            Ok(json!({"agent_key":agent,"discord_bot_token":token.as_str()}))
        }
        Some(GatewaySource::WhatsApp {
            app_id,
            waba_id,
            phone_number_id,
        }) => {
            if bot.platform != "whatsapp"
                || bot.credential_source != "user"
                || bot.platform_bot_id != *phone_number_id
            {
                return Err(AppError::Forbidden(
                    "native_whatsapp_identity_mismatch".into(),
                ));
            }
            let config = super::whatsapp_native::load(&state.db, bot)
                .await?
                .ok_or_else(|| AppError::OAuthAuthorityUnavailable)?;
            if config.meta_app_id != *app_id
                || config.waba_id != *waba_id
                || config.phone_number_id != *phone_number_id
            {
                return Err(AppError::Forbidden(
                    "native_whatsapp_identity_mismatch".into(),
                ));
            }
            let app_secret = super::channel_registration::open_secret(
                &state.encryption_keys,
                bot,
                "app_secret_encrypted",
            )
            .await
            .map_err(|_| AppError::OAuthAuthorityUnavailable)?
            .ok_or_else(|| AppError::OAuthAuthorityUnavailable)?;
            let app_secret = crate::crypto::guarded_utf8(app_secret)
                .map_err(|_| AppError::OAuthAuthorityUnavailable)?;
            let token =
                super::channel_bot_service::decrypt_bot_token(&state.encryption_keys, bot).await?;
            // The relay Verify Token is hash-only. Native management receives a
            // separate, envelope-encrypted token generated on its first
            // management request; it is never returned by the settings API.
            let verify_token = super::whatsapp_native::native_verify_token(
                &state.db,
                &state.encryption_keys,
                &config,
            )
            .await?;
            let bundle = super::whatsapp_native::Credentials::new(
                app_secret.to_string(),
                token.to_string(),
                verify_token.to_string(),
            )
            .and_then(|bundle| {
                serde_json::to_value(bundle).map_err(|_| AppError::OAuthAuthorityUnavailable)
            })?;
            Ok(json!({"agent_key":agent,"credentials":{"whatsapp":bundle},
                "source":{"app_id":app_id,"waba_id":waba_id,"phone_number_id":phone_number_id}}))
        }
    }
}

/// Fixed origin, redirects disabled, 10-second deadline, 256 KiB response cap.
/// Neither errors nor logs include the credential, response body or message.
#[cfg(test)]
pub(crate) static TEST_DISCORD_BASES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, String>>,
> = std::sync::LazyLock::new(Default::default);
pub(crate) async fn discord_read(bot: &ChannelBot, token: &str, path: &str) -> AppResult<Value> {
    discord_read_at(&discord_base(bot), token, path).await
}
fn discord_base(bot: &ChannelBot) -> String {
    let _ = bot;
    #[cfg(test)]
    {
        let base = TEST_DISCORD_BASES.lock().unwrap().get(&bot.id).cloned();
        if let Some(base) = base {
            return base;
        }
    }
    "https://discord.com/api/v10".into()
}
async fn discord_read_at(base: &str, token: &str, path: &str) -> AppResult<Value> {
    let request = gateway::GATEWAY_HTTP_CLIENT
        .get(format!("{base}{path}"))
        .header(reqwest::header::AUTHORIZATION, format!("Bot {token}"));
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut response = request
            .send()
            .await
            .map_err(|_| AppError::OAuthAuthorityUnavailable)?;
        if !response.status().is_success() {
            return Err(AppError::OAuthAuthorityUnavailable);
        }
        let mut bytes = zeroize::Zeroizing::new(Vec::new());
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| AppError::OAuthAuthorityUnavailable)?
        {
            if bytes.len() + chunk.len() > 256 * 1024 {
                return Err(AppError::OAuthAuthorityUnavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| AppError::OAuthAuthorityUnavailable)
    })
    .await
    .map_err(|_| AppError::OAuthAuthorityUnavailable)?
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeActivity {
    Message,
    Notification,
}

fn nonempty(value: &Value, bound: usize) -> bool {
    value
        .as_str()
        .is_some_and(|s| !s.is_empty() && s.len() <= bound)
}

fn interaction(kind: &Value) -> bool {
    kind["type"] == "interaction"
        && nonempty(&kind["block_id"], 512)
        && nonempty(&kind["action_id"], 512)
        && kind.get("values").is_none_or(Value::is_object)
}

/// Retained changes name both their own dispatch and a different original.
/// Only their identities are interpreted. The patch, author and reaction data
/// never become message input, addressing evidence or execution authority.
fn message_change<'a>(activity: &'a Value, source: &str) -> Option<(&'a str, &'a str)> {
    let kind = &activity["kind"];
    let ce = &kind["ce"];
    let subject = ce["subject"].as_str()?;
    let original = &ce["data"]["original_event_id"];
    (kind["type"] == "event"
        && ce["specversion"] == "1.0"
        && ce["source"] == source
        && ce["id"] == activity["event_id"]
        && nonempty(&ce["subject"], 512)
        && ce["data"]["message_id"] == subject
        && nonempty(original, 512)
        && original != &ce["id"])
        .then_some((ce["type"].as_str()?, subject))
}

fn discord_activity(row: &NyxbotChannel, context: &Value, bot: &str) -> Option<NativeActivity> {
    use super::discord_gateway::valid_message_id as snowflake;
    let a = &context["activity"];
    let c = &a["conversation"];
    if row.platform != "discord"
        || row.binding_id.is_none()
        || row.gateway_bot_id.as_deref() != Some(bot)
        || a["source"].as_object().is_none_or(|s| s.len() != 2)
        || a["source"]["type"] != "discord"
        || a["source"]["bot_id"] != bot
        || !matches!(c["kind"].as_str(), Some("private" | "group"))
        || !c["id"].as_str().is_some_and(snowflake)
        || !(c["thread_id"].is_null() || (c["kind"] == "group" && c["thread_id"] == c["id"]))
    {
        return None;
    }
    let event = a["event_id"]
        .as_str()?
        .strip_prefix("discord:")?
        .strip_prefix(bot)?
        .strip_prefix(':')?;
    let human = a["actor"]["kind"] == "human"
        && a["actor"]["id"]
            .as_str()
            .is_some_and(|s| snowflake(s) && s != bot);
    let kind = &a["kind"];
    if kind["type"] == "message" {
        return (human
            && snowflake(event)
            && kind["mentions_bot"].is_boolean()
            && kind["reply_to"].is_null()
            && a["thread"].is_null()
            && kind["text"].as_str().is_some_and(|s| s.len() <= 32 * 1024)
            && kind["attachments"]
                .as_array()
                .is_some_and(|s| s.len() <= 32))
        .then_some(NativeActivity::Message);
    }
    if interaction(kind) {
        return (human && event.strip_prefix("interaction:").is_some_and(snowflake))
            .then_some(NativeActivity::Notification);
    }
    let (change, message) = message_change(a, &format!("urn:cmaeg:discord:{bot}"))?;
    if !snowflake(message) {
        return None;
    }
    let unknown = a["actor"]["kind"] == "unknown" && a["actor"]["id"] == "unknown";
    let data = &kind["ce"]["data"];
    let original = data["original_event_id"]
        .as_str()?
        .strip_prefix("discord:")?
        .strip_prefix(bot)?
        .strip_prefix(':')?;
    if change == "cma.message.reaction.updated.v1" {
        // For a confirmed outbound reply, CMA names the reply in the subject
        // and the dispatch that produced it in the receipt's original_event_id.
        let target_matches = match data["target_kind"].as_str()? {
            "inbound" => original == message,
            "outbound" => {
                !original.is_empty()
                    && original != message
                    && data["target_author"]["kind"] == "bot"
                    && data["target_author"]["id"] == bot
            }
            _ => false,
        };
        return ((human || unknown)
            && target_matches
            && event
                .strip_prefix("reaction:")
                .is_some_and(|id| uuid::Uuid::try_parse(id).is_ok()))
        .then_some(NativeActivity::Notification);
    }
    let suffix = event.strip_prefix(message)?.strip_prefix(':')?;
    if original != message {
        return None;
    }
    let valid = match change {
        "cma.message.deleted.v1" => unknown && suffix == "delete",
        "cma.message.updated.v1" => {
            human
                && suffix
                    .strip_prefix("edit:")
                    .is_some_and(|s| s.parse::<u128>().is_ok())
        }
        _ => false,
    };
    valid.then_some(NativeActivity::Notification)
}

pub(crate) fn provider_activity(row: &NyxbotChannel, context: &Value) -> Option<NativeActivity> {
    let a = &context["activity"];
    if context["schema_version"] != 1
        || a["schema_version"] != 1
        || context["channel_id"].as_str()? != row.gateway_channel_id.as_deref()?
        || !nonempty(&context["event_ref"], 4096)
    {
        return None;
    }
    match row.gateway_source.as_ref()? {
        GatewaySource::Discord { bot_id } => discord_activity(row, context, bot_id),
        GatewaySource::WhatsApp {
            app_id,
            waba_id,
            phone_number_id,
        } => {
            let source = &a["source"];
            let actor = &a["actor"];
            let c = &a["conversation"];
            if row.platform != "whatsapp"
                || source["type"] != "whatsapp"
                || source["app_id"].as_str() != Some(app_id)
                || source["waba_id"].as_str() != Some(waba_id)
                || source["phone_number_id"].as_str() != Some(phone_number_id)
                || actor["kind"] != "unknown"
                || !super::whatsapp_native::numeric_id(actor["id"].as_str()?)
                || c["kind"] != "private"
                || c["id"] != actor["id"]
                || !c["thread_id"].is_null()
                || !nonempty(&a["event_id"], 256)
            {
                return None;
            }
            let kind = &a["kind"];
            if kind["type"] == "message" {
                return (kind["text"].as_str().is_some_and(|s| s.len() <= 32 * 1024)
                    && kind["attachments"]
                        .as_array()
                        .is_none_or(|items| items.len() <= 32))
                .then_some(NativeActivity::Message);
            }
            let id = a["event_id"].as_str()?;
            let digest = if interaction(kind) {
                id.strip_prefix("native-whatsapp-flow:")
                    .or_else(|| id.strip_prefix("whatsapp:"))?
            } else {
                id.strip_prefix("whatsapp:")?
            };
            if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let uri = format!("urn:cma:whatsapp:{app_id}:{waba_id}:{phone_number_id}");
            (interaction(kind)
                || matches!(
                    message_change(a, &uri),
                    Some((
                        "cma.message.updated.v1"
                            | "cma.message.deleted.v1"
                            | "cma.message.reaction.updated.v1",
                        _
                    ))
                ))
            .then_some(NativeActivity::Notification)
        }
        GatewaySource::Unsupported => None,
    }
}

/// A delayed outbound send may use only an original message's reference.
pub(crate) fn provider_context(row: &NyxbotChannel, context: &Value) -> bool {
    provider_activity(row, context) == Some(NativeActivity::Message)
}
pub(crate) fn message_identity<'a>(
    row: &NyxbotChannel,
    activity: &'a Value,
) -> AppResult<(&'static str, &'a str)> {
    match &row.gateway_source {
        Some(GatewaySource::Discord { bot_id }) => activity["event_id"]
            .as_str()
            .and_then(|id| id.strip_prefix(&format!("discord:{bot_id}:")))
            .filter(|id| super::discord_gateway::valid_message_id(id))
            .map(|id| ("discord-inbound", id))
            .ok_or_else(|| AppError::ValidationError("Invalid native message identity".into())),
        Some(GatewaySource::WhatsApp {
            app_id,
            waba_id,
            phone_number_id,
        }) => activity["event_id"]
            .as_str()
            .filter(|id| super::channel_delivery_service::valid_message_id(id))
            .filter(|_| {
                activity["source"]["type"] == "whatsapp"
                    && activity["source"]["app_id"].as_str() == Some(app_id)
                    && activity["source"]["waba_id"].as_str() == Some(waba_id)
                    && activity["source"]["phone_number_id"].as_str() == Some(phone_number_id)
            })
            .map(|id| ("whatsapp-inbound", id))
            .ok_or_else(|| AppError::ValidationError("Invalid native message identity".into())),
        None | Some(GatewaySource::Unsupported) => {
            Err(AppError::ValidationError("Native source required".into()))
        }
    }
}

/// Stable status codes only; never gateway prose or credentials.
pub(crate) async fn record_activation(
    db: &mongodb::Database,
    row: &NyxbotChannel,
    body: &Value,
) -> AppResult<()> {
    if row.gateway_source.is_none() {
        return Ok(());
    }
    let state = match row.gateway_source.as_ref() {
        Some(GatewaySource::WhatsApp { .. }) => &body["native_whatsapp_activation"]["state"],
        _ => &body["native_discord_activation"]["state"],
    };
    let status = state
        .as_str()
        .filter(|s| {
            matches!(
                *s,
                "disabled"
                    | "creation_pending"
                    | "routing_required"
                    | "provider_unavailable"
                    | "admissions_paused"
                    | "selected"
                    | "not_selected"
                    | "capacity_exceeded"
                    | "pending_discovery"
            )
        })
        .unwrap_or("unknown");
    db.collection::<NyxbotChannel>(crate::models::nyxbot_channel::COLLECTION_NAME).update_one(
        bson::doc! {"_id":&row.id,"gateway_source":bson::to_bson(&row.gateway_source).map_err(|_|AppError::OAuthAuthorityUnavailable)?},
        bson::doc! {"$set":{"gateway_native_activation":status,"gateway_native_activation_detail":bson::Bson::Null,"gateway_native_activation_operation":bson::Bson::Null,"delivery_checked_at":bson::DateTime::now()}}).await?;
    Ok(())
}

fn timestamp(value: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value.as_str()?)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// Parse the authoritative connection projection returned by CMA. A future
/// retry remains inconclusive, while a null or already-due retry makes a
/// not-ready report conclusive. Stale projections are authoritative down
/// evidence even when CMA masks the booleans.
pub(crate) fn terminal_discord_failure(code: &str) -> Option<&'static str> {
    [
        "disallowed_intents",
        "invalid_intents",
        "missing_message_content_intent",
        "authentication_failed",
        "discovery_unauthorized",
        "bot_identity_mismatch",
        "sharding_required",
        "sharding_unsupported",
        "unsupported_version",
        "invalid_configuration",
        "hello_timeout",
        "hello_invalid",
        "protocol",
    ]
    .into_iter()
    .find(|allowed| *allowed == code)
}

pub(crate) fn discord_intents_failure(code: &str) -> bool {
    matches!(
        code,
        "disallowed_intents" | "invalid_intents" | "missing_message_content_intent"
    )
}

fn discord_connection_state(
    connection: &Value,
) -> Option<(DateTime<Utc>, bool, Option<&'static str>)> {
    if connection["scope"] != "serving_instance" {
        return None;
    }
    let terminal = connection["last_failure_code"]
        .as_str()
        .and_then(terminal_discord_failure);
    if let Some(code) = terminal
        && connection["outcome"] == "blocked"
        && connection["stale"] == false
        && connection.get("retry_at").is_some_and(Value::is_null)
        && ["connected", "authenticated", "ready"]
            .iter()
            .all(|key| connection[*key] == false)
        && (matches!(
            connection["lease"].as_str(),
            Some("acquired" | "released" | "lost")
        ) || (connection["lease"] == "unknown"
            && matches!(
                code,
                "discovery_unauthorized"
                    | "bot_identity_mismatch"
                    | "sharding_unsupported"
                    | "invalid_configuration"
                    | "protocol"
            )))
    {
        return Some((timestamp(&connection["observed_at"])?, true, Some(code)));
    }
    if connection["lease"] != "acquired" {
        return None;
    }
    let observed_at = timestamp(&connection["observed_at"])?;
    let stale = connection["stale"].as_bool()?;
    let retry_at = connection.get("retry_at")?;
    let retry_at = if retry_at.is_null() {
        None
    } else {
        Some(timestamp(retry_at)?)
    };
    if stale {
        if ["connected", "authenticated", "ready"].iter().any(|key| {
            !connection
                .get(*key)
                .is_some_and(|value| value.is_null() || value.is_boolean())
        }) {
            return None;
        }
        return Some((observed_at, true, None));
    }
    let connected = connection["connected"].as_bool()?;
    let authenticated = connection["authenticated"].as_bool()?;
    let ready = connection["ready"].as_bool()?;
    if connected && authenticated && ready {
        return Some((observed_at, false, None));
    }
    match retry_at {
        None => Some((observed_at, true, None)),
        Some(retry_at) if retry_at <= observed_at => Some((observed_at, true, None)),
        Some(_) => None,
    }
}

fn response_matches_discord_identity(row: &NyxbotChannel, body: &Value, bot_id: &str) -> bool {
    if body
        .get("channel_id")
        .is_some_and(|id| id.as_str() != row.gateway_channel_id.as_deref())
        || body["provider"]
            .get("binding_id")
            .is_some_and(|id| id.as_str() != row.binding_id.as_deref())
    {
        return false;
    }
    body["definition"].get("sources").is_none_or(|sources| {
        sources.as_array().is_some_and(|sources| {
            sources.len() == 1
                && sources[0]["type"] == "discord"
                && sources[0]["bot_id"].as_str() == Some(bot_id)
        })
    })
}

/// Persist one authoritative Discord status observation with binding, remote
/// channel and provider identity fences. Down wins an equal observed_at tie.
pub(crate) async fn record_discord_connection(
    db: &mongodb::Database,
    row: &NyxbotChannel,
    body: &Value,
) -> AppResult<()> {
    let (Some(binding_id), Some(gateway_channel_id), Some(GatewaySource::Discord { bot_id })) = (
        &row.binding_id,
        &row.gateway_channel_id,
        &row.gateway_source,
    ) else {
        return Ok(());
    };
    if !ready(row) || !response_matches_discord_identity(row, body, bot_id) {
        return Ok(());
    }
    let Some((observed_at, down, failure_code)) =
        discord_connection_state(&body["native_discord_activation"]["connection"])
    else {
        return Ok(());
    };
    let observation = crate::models::nyxbot_channel::DiscordConnectionObservation {
        binding_id: binding_id.clone(),
        gateway_channel_id: gateway_channel_id.clone(),
        bot_id: bot_id.clone(),
        observed_at,
        down,
        failure_code: failure_code.map(str::to_owned),
    };
    let observed_at = bson::DateTime::from_chrono(observed_at);
    let mut newer = vec![
        bson::doc! {"gateway_discord_connection.binding_id": {"$ne": binding_id}},
        bson::doc! {"gateway_discord_connection.gateway_channel_id": {"$ne": gateway_channel_id}},
        bson::doc! {"gateway_discord_connection.bot_id": {"$ne": bot_id}},
        bson::doc! {"gateway_discord_connection.observed_at": {"$lt": observed_at}},
    ];
    if down {
        newer.push(bson::doc! {
            "gateway_discord_connection.observed_at": observed_at,
            "gateway_discord_connection.down": false,
        });
    }
    let before = db
        .collection::<NyxbotChannel>(crate::models::nyxbot_channel::COLLECTION_NAME)
        .find_one_and_update(
            bson::doc! {
                "_id": &row.id,
                "user_id": &row.user_id,
                "channel_bot_id": &row.channel_bot_id,
                "bot_owner_id": &row.bot_owner_id,
                "binding_id": binding_id,
                "gateway_channel_id": gateway_channel_id,
                "gateway_record_id": &row.gateway_record_id,
                "gateway_version": &row.gateway_version,
                "gateway_source.type": "discord",
                "gateway_source.bot_id": bot_id,
                "status": "active",
                "transport": "gateway",
                "gateway_native_phase": "ready",
                "gateway_setup_release_id": null,
                "pending_agent_api_key_id": null,
                "$or": newer,
            },
            bson::doc! {"$set": {"gateway_discord_connection": bson::to_document(&observation).map_err(|error| AppError::Internal(error.to_string()))?}},
        )
        .await?;
    if down
        && let Some(before) = before
        && !before
            .gateway_discord_connection
            .as_ref()
            .is_some_and(|saved| {
                saved.binding_id == *binding_id
                    && saved.gateway_channel_id == *gateway_channel_id
                    && saved.bot_id == *bot_id
                    && saved.down
            })
    {
        let bot = super::channel_bot_service::get_bot(db, &row.channel_bot_id).await?;
        if bot.is_active
            && bot.platform == "discord"
            && bot.platform_bot_id == *bot_id
            && bot.user_id == row.bot_owner_id.as_ref().unwrap_or(&row.user_id).as_str()
        {
            let intake =
                super::channel_bot_health::discord::connection_down_intake(Some(row), &observation);
            let recommendation = super::channel_bot_health::discord::advice(&intake)
                .expect("native connection down recommendation");
            super::channel_bot_health::notify_failure(db, &bot, &recommendation);
        }
    }
    Ok(())
}

pub(crate) async fn check_status(state: &AppState, row: &NyxbotChannel) -> AppResult<()> {
    let Some(channel) = row.gateway_channel_id.as_deref() else {
        return Ok(());
    };
    let creator = gateway::creator_bearer(state, &row.user_id)?;
    let path = format!(
        "/channels/{}",
        url::form_urlencoded::byte_serialize(channel.as_bytes()).collect::<String>()
    );
    let result =
        gateway::gateway_call(state, reqwest::Method::GET, &path, &creator, None, None).await?;
    record_activation(&state.db, row, &result.body).await?;
    if matches!(
        row.gateway_source.as_ref(),
        Some(GatewaySource::Discord { .. })
    ) && (200..300).contains(&result.status)
    {
        record_discord_connection(&state.db, row, &result.body).await?;
    }
    if matches!(
        row.gateway_source.as_ref(),
        Some(GatewaySource::WhatsApp { .. })
    ) {
        let Some(bot) = state
            .db
            .collection::<crate::models::channel_bot::ChannelBot>(
                crate::models::channel_bot::COLLECTION_NAME,
            )
            .find_one(bson::doc! {"_id": &row.channel_bot_id})
            .await?
        else {
            return Ok(());
        };
        let Some(config) = super::whatsapp_native::load(&state.db, &bot).await? else {
            return Ok(());
        };
        let mut latest = None;
        let activities = result.body["activities"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(result.body["activity"].as_array().into_iter().flatten())
            .take(50);
        for activity in activities {
            if let Some(summary) = super::whatsapp_native::delivery::summarize(&config, activity) {
                latest = summary
                    .observations
                    .into_iter()
                    .max_by_key(|observation| observation.confirmed_at);
            }
        }
        if let Some(observation) = latest {
            state
                .db
                .collection::<NyxbotChannel>(crate::models::nyxbot_channel::COLLECTION_NAME)
                .update_one(
                    bson::doc! {
                        "_id": &row.id,
                        "gateway_source": bson::to_bson(&row.gateway_source)
                            .map_err(|_| AppError::OAuthAuthorityUnavailable)?,
                    },
                    bson::doc! {
                        "$set": {
                            "gateway_native_delivery": format!("cma_receipt_{}", observation.status),
                            "delivery_checked_at": bson::DateTime::now(),
                        }
                    },
                )
                .await?;
        }
    }
    Ok(())
}

pub(crate) fn matches_identity(source: &GatewaySource, value: &Value) -> bool {
    match source {
        GatewaySource::Discord { bot_id } => {
            value["type"] == "discord" && value["bot_id"].as_str() == Some(bot_id)
        }
        GatewaySource::WhatsApp {
            app_id,
            waba_id,
            phone_number_id,
        } => {
            value["type"] == "whatsapp"
                && value["app_id"].as_str() == Some(app_id)
                && value["waba_id"].as_str() == Some(waba_id)
                && value["phone_number_id"].as_str() == Some(phone_number_id)
        }
        GatewaySource::Unsupported => false,
    }
}
pub(crate) fn validate_created(row: &NyxbotChannel, body: &Value) -> AppResult<()> {
    if let Some(source) = &row.gateway_source {
        let activation = match source {
            GatewaySource::WhatsApp { .. } => &body["native_whatsapp_activation"]["state"],
            _ => &body["native_discord_activation"]["state"],
        };
        if !matches!(activation.as_str(), Some("selected" | "pending_discovery")) {
            return Err(AppError::ValidationError(
                "gateway_native_activation_unavailable".into(),
            ));
        }
        if !body["definition"]["sources"]
            .as_array()
            .is_some_and(|s| s.len() == 1 && matches_identity(source, &s[0]))
        {
            return Err(AppError::ValidationError(
                "gateway_native_source_mismatch".into(),
            ));
        }
        if matches!(source, GatewaySource::WhatsApp { .. })
            && body["endpoints"]["whatsapp_webhook_url"]
                .as_str()
                .is_none_or(str::is_empty)
        {
            return Err(AppError::ValidationError(
                "native_whatsapp_webhook_unavailable".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::{self, doc};
    use serde_json::json;

    #[test]
    fn discord_native_connection_parser_preserves_authority_and_retry_rules() {
        let observed = "2026-11-26T00:00:00Z";
        let before = "2026-11-25T23:59:00Z";
        let future = "2026-11-26T00:05:00Z";
        let cases = [
            (
                json!({
                    "scope":"serving_instance", "lease":"acquired", "stale":false,
                    "connected":false, "authenticated":false, "ready":false,
                    "observed_at":observed, "retry_at":null
                }),
                Some(true),
            ),
            (
                json!({
                    "scope":"serving_instance", "lease":"acquired", "stale":false,
                    "connected":false, "authenticated":false, "ready":false,
                    "observed_at":observed, "retry_at":before
                }),
                Some(true),
            ),
            (
                json!({
                    "scope":"serving_instance", "lease":"acquired", "stale":false,
                    "connected":false, "authenticated":false, "ready":false,
                    "observed_at":observed, "retry_at":future
                }),
                None,
            ),
            (
                json!({
                    "scope":"serving_instance", "lease":"acquired", "stale":false,
                    "connected":true, "authenticated":true, "ready":true,
                    "observed_at":observed, "retry_at":future
                }),
                Some(false),
            ),
            (
                json!({
                    "scope":"serving_instance", "lease":"acquired", "stale":true,
                    "connected":null, "authenticated":null, "ready":null,
                    "observed_at":observed, "valid_until":"2026-11-25T00:00:00Z",
                    "retry_at":null
                }),
                Some(true),
            ),
            (
                json!({
                    "scope":"serving_instance", "lease":"unknown", "stale":false,
                    "connected":false, "authenticated":false, "ready":false,
                    "observed_at":observed, "retry_at":future
                }),
                None,
            ),
            (
                json!({
                    "scope":"serving_instance", "lease":"released", "stale":false,
                    "connected":false, "authenticated":false, "ready":false,
                    "observed_at":observed, "retry_at":null
                }),
                None,
            ),
            (json!({}), None),
            (
                json!({
                    "scope":"serving_instance", "lease":"acquired", "stale":false,
                    "connected":false, "authenticated":false, "ready":"false",
                    "observed_at":observed, "retry_at":null
                }),
                None,
            ),
        ];
        for (connection, expected) in cases {
            assert_eq!(
                discord_connection_state(&connection).map(|(_, down, _)| down),
                expected,
                "{connection}"
            );
        }
    }

    fn row() -> NyxbotChannel {
        bson::from_document(doc! {
            "_id": "channel", "user_id": "owner", "channel_bot_id": "bot",
            "platform": "whatsapp", "bot_label": "WhatsApp", "transport": "gateway",
            "status": "active", "route_api_key_id": "route", "gateway_channel_id": "channel",
            "gateway_record_id": "record", "gateway_native_phase": "ready", "binding_id": "binding",
            "gateway_source": {"type":"whatsapp", "app_id":"111", "waba_id":"222", "phone_number_id":"333"},
            "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now(),
        })
        .expect("source test row")
    }

    fn source_value() -> Value {
        json!({"type":"whatsapp", "app_id":"111", "waba_id":"222", "phone_number_id":"333"})
    }

    #[test]
    fn whatsapp_capability_negotiation_requires_all_write_guards() {
        let base = json!({"relay_authoring": {
            "native_whatsapp_writes_enabled": true,
            "native_whatsapp_auto_activation_enabled": true,
            "multi_consumer_writes_enabled": true,
        }});
        assert!(whatsapp_capable(&base));
        for field in [
            "native_whatsapp_writes_enabled",
            "native_whatsapp_auto_activation_enabled",
            "multi_consumer_writes_enabled",
        ] {
            let mut unavailable = base.clone();
            unavailable["relay_authoring"][field] = json!(false);
            assert!(!whatsapp_capable(&unavailable), "{field}");
        }
    }

    #[test]
    fn whatsapp_policy_is_private_only_and_scoped_non_human() {
        let row = row();
        let mut policy = json!({"reply": {"thread_contract": {"version": 1}},
            "sources": [{}], "routing": {"old": true}});
        apply_policy(&row, &mut policy);
        assert_eq!(policy["routing"]["default_consumer"]["non_human"], true);
        assert_eq!(
            policy["sources"],
            json!([{
                "type":"whatsapp", "app_id":"111", "waba_id":"222", "phone_number_id":"333",
                "admission":{"type":"all", "groups":[]}
            }])
        );
        assert!(policy["reply"].get("thread_contract").is_none());
        let channel = super::super::nyxbot_gateway_policy::channel_request(&policy);
        assert!(channel.get("routing").is_none());
        assert_eq!(channel["sources"], policy["sources"]);
        assert_eq!(policy["routing"]["default_consumer"]["non_human"], true);
    }

    #[test]
    fn whatsapp_context_and_identity_require_exact_source_and_private_account() {
        let row = row();
        let context = json!({"schema_version":1, "channel_id":"channel", "event_ref":"opaque",
            "activity":{"schema_version":1, "event_id":"wa-native-message",
                "source":{"type":"whatsapp", "app_id":"111", "waba_id":"222", "phone_number_id":"333"},
                "actor":{"kind":"unknown", "id":"0015551234567"},
                "conversation":{"kind":"private", "id":"0015551234567", "thread_id":null},
                "kind":{"type":"message", "text":"hello", "attachments":[]}}});
        assert!(provider_context(&row, &context));
        let (namespace, id) = message_identity(&row, &context["activity"]).unwrap();
        assert_eq!(namespace, "whatsapp-inbound");
        assert_eq!(id, "wa-native-message");
        for (path, value) in [
            ("/activity/source/app_id", json!("999")),
            ("/activity/source/phone_number_id", json!("999")),
            ("/activity/actor/kind", json!("human")),
            ("/activity/conversation/kind", json!("group")),
            ("/activity/conversation/id", json!("group")),
            ("/activity/kind/type", json!("interaction")),
        ] {
            let mut changed = context.clone();
            *changed.pointer_mut(path).expect(path) = value;
            assert!(!provider_context(&row, &changed), "{path}");
        }
        assert!(message_identity(&row, &json!({"event_id":"bad\nvalue"})).is_err());
    }

    #[test]
    fn whatsapp_created_response_is_fenced_to_activation_source_and_webhook() {
        let row = row();
        let mut body = json!({
            "native_whatsapp_activation":{"state":"selected"},
            "definition":{"sources":[{}] },
            "endpoints":{"whatsapp_webhook_url":"https://gateway.example/whatsapp"}
        });
        body["definition"]["sources"][0] = source_value();
        assert!(validate_created(&row, &body).is_ok());
        body["definition"]["sources"][0]["waba_id"] = json!("999");
        assert!(validate_created(&row, &body).is_err());
        body["definition"]["sources"][0] = source_value();
        body["endpoints"]["whatsapp_webhook_url"] = json!(null);
        assert!(validate_created(&row, &body).is_err());
    }

    #[test]
    fn whatsapp_ready_requires_native_transport_fence() {
        let mut row = row();
        assert!(ready(&row));
        row.transport = "direct".into();
        assert!(!ready(&row));
        row.transport = "gateway".into();
        row.gateway_native_phase = Some("preparing".into());
        assert!(!ready(&row));
    }
}

#[cfg(test)]
mod issue3176_tests {
    use super::*;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{header, method, path},
    };

    #[tokio::test]
    async fn ac2_application_intent_exact_flags_identity_and_unavailable_shapes() {
        for (body, expected) in [
            (
                json!({"id":"app","bot":{"id":"100","bot":true},"flags":1<<18}),
                Some(IntentCheck::Enabled),
            ),
            (
                json!({"id":"app","bot":{"id":"100","bot":true},"flags":1<<19}),
                Some(IntentCheck::Enabled),
            ),
            (
                json!({"id":"100","flags":1<<19}),
                Some(IntentCheck::Enabled),
            ),
            (
                json!({"id":"100","bot":null,"flags":1<<19}),
                Some(IntentCheck::Enabled),
            ),
            (
                json!({"bot":{"id":"100"},"flags":0}),
                Some(IntentCheck::Missing),
            ),
            (json!({"bot":{"id":"999","bot":true},"flags":1<<19}), None),
            (
                json!({"id":"100","bot":{"id":"100","bot":false},"flags":1<<19}),
                None,
            ),
            (json!({"id":"999","flags":1<<19}), None),
            (json!({"id":"100"}), None),
            (json!({"id":"100","flags":null}), None),
            (json!({"id":"100","flags":"524288"}), None),
            (json!({"id":"100","flags":-1}), None),
            (json!({"id":"100","flags":1.5}), None),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/applications/@me"))
                .and(header("authorization", "Bot fixture-secret"))
                .respond_with(ResponseTemplate::new(200).set_body_json(body.clone()))
                .expect(1)
                .mount(&server)
                .await;
            assert_eq!(
                discord_application_intent(&server.uri(), "fixture-secret", "100")
                    .await
                    .ok(),
                expected,
                "{body}"
            );
            let requests = server.received_requests().await.unwrap();
            assert!(!requests[0].url.as_str().contains("fixture-secret"));
            assert!(requests[0].body.is_empty());
        }
    }

    #[tokio::test]
    async fn ac2_application_intent_http_size_redirect_and_timeout_fail_closed() {
        for response in [
            ResponseTemplate::new(401),
            ResponseTemplate::new(500),
            ResponseTemplate::new(302).insert_header("location", "https://invalid.example/"),
            ResponseTemplate::new(200).set_body_string("x".repeat(256 * 1024 + 1)),
            ResponseTemplate::new(200).set_delay(std::time::Duration::from_secs(11)),
        ] {
            let server = MockServer::start().await;
            Mock::given(path("/applications/@me"))
                .respond_with(response)
                .expect(1)
                .mount(&server)
                .await;
            let error = discord_application_intent(&server.uri(), "fixture-secret", "100")
                .await
                .unwrap_err();
            assert_eq!(selection_error_code(error), "gateway_native_unavailable");
        }
        assert_eq!(
            selection_error_code(AppError::ValidationError(
                DISCORD_MESSAGE_CONTENT_REQUIRED.into()
            )),
            DISCORD_MESSAGE_CONTENT_REQUIRED
        );
    }

    fn blocked(code: &str, lease: &str) -> Value {
        json!({"scope":"serving_instance","outcome":"blocked","observed_at":"2026-12-01T01:00:00Z",
            "lease":lease,"stale":false,"retry_at":null,"connected":false,"authenticated":false,"ready":false,"last_failure_code":code})
    }

    #[test]
    fn ac4_ac5_terminal_parser_closed_allowlists_and_exact_negative_shapes() {
        let codes = [
            "disallowed_intents",
            "invalid_intents",
            "missing_message_content_intent",
            "authentication_failed",
            "discovery_unauthorized",
            "bot_identity_mismatch",
            "sharding_required",
            "sharding_unsupported",
            "unsupported_version",
            "invalid_configuration",
            "hello_timeout",
            "hello_invalid",
            "protocol",
        ];
        for code in codes {
            for lease in ["acquired", "released", "lost", "unknown", "contended"] {
                let result = discord_connection_state(&blocked(code, lease));
                let allowed = matches!(lease, "acquired" | "released" | "lost")
                    || lease == "unknown"
                        && matches!(
                            code,
                            "discovery_unauthorized"
                                | "bot_identity_mismatch"
                                | "sharding_unsupported"
                                | "invalid_configuration"
                                | "protocol"
                        );
                assert_eq!(
                    result.map(|(_, down, saved)| (down, saved)),
                    allowed.then_some((true, Some(code))),
                    "{code} {lease}"
                );
            }
        }
        for (key, value) in [
            ("scope", json!("other_instance")),
            ("outcome", json!("retrying")),
            ("stale", json!(true)),
            ("retry_at", json!("2026-12-01T02:00:00Z")),
            ("connected", json!(true)),
            ("authenticated", json!(true)),
            ("ready", json!(true)),
            ("last_failure_code", json!("new_unknown_code")),
        ] {
            let mut report = blocked("disallowed_intents", "released");
            report[key] = value;
            assert!(discord_connection_state(&report).is_none(), "{key}");
        }
        for key in [
            "scope",
            "outcome",
            "stale",
            "retry_at",
            "connected",
            "authenticated",
            "ready",
            "last_failure_code",
            "observed_at",
        ] {
            let mut report = blocked("disallowed_intents", "released");
            report.as_object_mut().unwrap().remove(key);
            assert!(discord_connection_state(&report).is_none(), "missing {key}");
        }
        let mut legacy = blocked("new_unknown_code", "acquired");
        legacy.as_object_mut().unwrap().remove("outcome");
        assert_eq!(
            discord_connection_state(&legacy).map(|(_, down, code)| (down, code)),
            Some((true, None))
        );
    }
}
