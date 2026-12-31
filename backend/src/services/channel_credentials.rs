//! Live owner-bound OAuth credentials for channel operations.

use bson::doc;
use zeroize::Zeroizing;

use super::channel_platform::{CredentialResolution, PlatformAdapter};
use crate::crypto::aes::EncryptionKeys;
use crate::errors::{AppError, AppResult};
use crate::models::{
    channel_bot::ChannelBot, provider_config::ProviderConfig, user_api_key::UserApiKey,
};

fn reconnect(cause: &str) -> AppError {
    AppError::ValidationError(format!("{cause}. Reconnect the channel account."))
}

pub async fn connection_token(
    db: &mongodb::Database,
    keys: &EncryptionKeys,
    owner: &str,
    connection_id: &str,
    provider_slug: &str,
    required_scopes: &[&str],
) -> AppResult<Zeroizing<String>> {
    let collection = crate::services::service_history::collection::<UserApiKey>(
        db,
        crate::models::user_api_key::COLLECTION_NAME,
    );
    let load = || collection.find_one(doc! { "_id": connection_id, "user_id": owner });
    let mut key = load().await?.ok_or_else(|| {
        reconnect("Connected OAuth credential was deleted or belongs to another owner")
    })?;
    let provider = db
        .collection::<ProviderConfig>(crate::models::provider_config::COLLECTION_NAME)
        .find_one(doc! { "slug": provider_slug, "is_active": true })
        .await?
        .ok_or_else(|| reconnect("OAuth provider is unavailable"))?;
    validate_connection(&key, &provider, required_scopes)?;
    if key
        .expires_at
        .is_some_and(|expiry| expiry <= chrono::Utc::now() + chrono::Duration::seconds(60))
    {
        if key.refresh_token_encrypted.is_none() {
            return Err(reconnect(
                "Connected OAuth credential expired without refresh access",
            ));
        }
        match super::user_token_service::refresh_user_api_key_in_place(db, keys, &key, None).await {
            Ok(_) => {}
            Err(_) => {
                // The existing refresh machinery classifies permanent failures and fences rotation.
                let current = load()
                    .await?
                    .ok_or_else(|| reconnect("Connected OAuth credential was deleted"))?;
                validate_connection(&current, &provider, required_scopes)?;
                return Err(AppError::ChannelPlatformError(
                    "OAuth refresh is temporarily unavailable; retry later".to_string(),
                ));
            }
        }
    }
    // Re-read after refresh so a revoked row can never fall back to a cached token.
    key = load()
        .await?
        .ok_or_else(|| reconnect("Connected OAuth credential was deleted"))?;
    validate_connection(&key, &provider, required_scopes)?;
    if key
        .expires_at
        .is_some_and(|expiry| expiry <= chrono::Utc::now())
    {
        return Err(AppError::ChannelPlatformError(
            "OAuth refresh has not produced a live access token; retry later".to_string(),
        ));
    }
    let encrypted = key
        .access_token_encrypted
        .as_deref()
        .ok_or_else(|| reconnect("Connected OAuth credential has no access token"))?;
    let bytes = super::credential_record_service::CredentialRecord::key(&key)
        .decrypt(keys, "access_token_encrypted", encrypted)
        .await?;
    let token = std::str::from_utf8(&bytes)
        .map_err(|_| reconnect("Connected OAuth credential is invalid"))?;
    if token.is_empty() {
        return Err(reconnect("Connected OAuth credential is empty"));
    }
    Ok(Zeroizing::new(token.to_string()))
}

fn validate_connection(
    key: &UserApiKey,
    provider: &ProviderConfig,
    scopes: &[&str],
) -> AppResult<()> {
    if key.credential_type != "oauth2"
        || key.provider_config_id.as_deref() != Some(provider.id.as_str())
    {
        return Err(reconnect("Connection uses a different OAuth provider"));
    }
    if key.status != "active" {
        return Err(reconnect(
            "Connected OAuth credential was revoked, expired, or authorization failed",
        ));
    }
    if key.credential_source.as_deref() == Some("byo")
        || key.user_oauth_client_id_encrypted.is_some()
    {
        return Err(reconnect(
            "Connection must use the platform OAuth application",
        ));
    }
    let grants = key.token_scopes.as_deref().unwrap_or_default();
    if scopes.iter().any(|scope| {
        !grants
            .split(|c: char| c.is_whitespace() || c == ',')
            .any(|granted| {
                granted == *scope
                    || (provider.slug == "twitter" && *scope == "media.write" && granted == "media")
            })
    }) {
        return Err(reconnect(
            "Connection is missing required permissions; renewed consent is required",
        ));
    }
    Ok(())
}

pub async fn resolve_bot_token(
    db: &mongodb::Database,
    keys: &EncryptionKeys,
    adapter: &dyn PlatformAdapter,
    bot: &ChannelBot,
) -> AppResult<Zeroizing<String>> {
    if super::channel_adapters::meta::is_meta(&bot.platform)
        && bot
            .meta_binding
            .as_ref()
            .is_some_and(|binding| binding.provider_revoked)
    {
        return Err(super::channel_adapters::meta::unreachable(
            "reconnect_required",
        ));
    }
    if bot.credential_source == "telegram_manager" {
        let values =
            super::telegram_manager_registry::values(db, keys, Some(&bot.platform_bot_id)).await?;
        if bot.platform != "telegram"
            || values.get("manager_bot_id") != Some(bot.platform_bot_id.as_str())
            || values.get("webhook_ready") != Some("true")
        {
            return Err(AppError::Conflict(
                "The Telegram manager configuration is unavailable.".into(),
            ));
        }
        return values
            .get(super::channel_adapters::telegram_new::MANAGER_TOKEN)
            .map(|token| Zeroizing::new(token.to_owned()))
            .ok_or_else(|| {
                AppError::Conflict("The Telegram manager token is unavailable.".into())
            });
    }
    let CredentialResolution::OAuthConnection {
        provider_slug,
        required_scopes,
    } = adapter.credential_resolution()
    else {
        return super::channel_bot_service::decrypt_bot_token(keys, bot).await;
    };
    let result = if bot.credential_source != "connection" {
        Err(reconnect("Bot is missing its OAuth connection"))
    } else if let Some(connection_id) = &bot.connection_id {
        connection_token(
            db,
            keys,
            &bot.user_id,
            connection_id,
            provider_slug,
            if bot.platform == "x" && super::channel_adapters::x::public_events_enabled(bot) {
                super::channel_adapters::x::PUBLIC_SCOPES
            } else {
                required_scopes
            },
        )
        .await
    } else {
        Err(reconnect("Bot is missing its OAuth connection"))
    };
    if let Err(AppError::ValidationError(cause)) = &result {
        fail_bot(
            db,
            bot,
            super::channel_bot_health::codes::RECONNECT_REQUIRED,
            cause,
        )
        .await?;
    }
    result
}

/// Moves a bot to `failed` once. `code` is a stable
/// `channel_bot_health::codes` value; `cause` is the user-facing text.
pub async fn fail_bot(
    db: &mongodb::Database,
    bot: &ChannelBot,
    code: &'static str,
    cause: &str,
) -> AppResult<()> {
    let mut filter = doc! { "_id": &bot.id, "is_active": true, "status": { "$ne": "failed" }, "connection_id": &bot.connection_id, "updated_at": bson::DateTime::from_chrono(bot.updated_at) };
    if bot.platform == "x" {
        // Incomplete setup pauses delivery before failure is known. The first
        // actual failure claims that marker, preserving its cause and one audit.
        filter.remove("status");
        filter.insert("$or", vec![
            doc! {"status": {"$ne": "failed"}},
            doc! {"status": "failed", "error": super::channel_connection_webhook_service::SETUP_PENDING_ERROR},
        ]);
    }
    let result = db
        .collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
        .update_one(
            filter,
            doc! {
                "$set": { "status": "failed", "error": cause, "diagnostics.failure_reason": code, "updated_at": bson::DateTime::now() },
                "$unset": { "failure_reason": "" },
            },
        )
        .await?;
    if result.modified_count > 0 {
        audit_failure(db, bot, code, cause).await;
    }
    Ok(())
}

/// Audit and owner notice for one failure transition. Both are best-effort:
/// the status change has already committed and must not be reported as failed.
pub(crate) async fn audit_failure(
    db: &mongodb::Database,
    bot: &ChannelBot,
    code: &'static str,
    cause: &str,
) {
    let (recommendation, data) = failure_details(db, bot, code, cause).await;
    if let Err(error) =
        super::audit_service::log_system_event(db.clone(), "channel_bot_failed", Some(data)).await
    {
        tracing::warn!(%error, bot_id = %bot.id, "channel bot failure audit failed");
    }
    super::channel_bot_health::notify_failure(db, bot, &recommendation);
}

pub(super) async fn failure_details(
    db: &mongodb::Database,
    bot: &ChannelBot,
    code: &'static str,
    cause: &str,
) -> (super::channel_bot_health::Recommendation, serde_json::Value) {
    let mut failed = bot.clone();
    failed.status = "failed".into();
    failed.diagnostics.failure_reason = Some(code.into());
    let gateway = super::channel_bot_service::gateway_linked(db, &bot.id)
        .await
        .unwrap_or(false);
    let recommendation = super::channel_bot_health::recommend(
        &super::channel_bot_health::HealthFacts::for_bot(&failed, chrono::Utc::now(), gateway),
    );
    let data = serde_json::json!({
        "bot_id": bot.id, "owner_user_id": bot.user_id, "platform": bot.platform, "cause": cause,
        "failure_reason": code, "recommended_action": recommendation.action,
    });
    (recommendation, data)
}

pub struct ConnectionStart {
    pub connection_id: String,
    pub authorization_url: String,
    pub attempt_nonce: Option<String>,
    pub state_id: String,
    pub launch_proof: Zeroizing<String>,
}

impl std::fmt::Debug for ConnectionStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ConnectionStart([REDACTED])")
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn start_connection(
    db: &mongodb::Database,
    keys: &EncryptionKeys,
    base_url: &str,
    adapter: &dyn PlatformAdapter,
    actor: &str,
    owner: &str,
    label: &str,
) -> AppResult<ConnectionStart> {
    let CredentialResolution::OAuthConnection {
        provider_slug,
        required_scopes,
    } = adapter.credential_resolution()
    else {
        return Err(super::channel_managed::unavailable());
    };
    if label.trim().is_empty() || label.len() > 128 {
        return Err(AppError::ValidationError(
            "Label must be between 1 and 128 characters".to_string(),
        ));
    }
    let provider = db
        .collection::<ProviderConfig>(crate::models::provider_config::COLLECTION_NAME)
        .find_one(doc! { "slug": provider_slug, "is_active": true })
        .await?
        .ok_or_else(super::channel_managed::unavailable)?;
    if provider.client_id_encrypted.is_none() || provider.client_secret_encrypted.is_none() {
        return Err(super::channel_managed::unavailable());
    }
    let connection = uuid::Uuid::new_v4().to_string();
    let key = super::user_api_key_service::create_api_key(
        db,
        keys,
        owner,
        super::user_api_key_service::CreateApiKeyParams {
            label,
            credential_type: "oauth2",
            credential: "",
            access_token: None,
            refresh_token: None,
            token_scopes: None,
            expires_at: None,
            provider_config_id: Some(&provider.id),
            connection_id: Some(&connection),
            oauth_client_id: None,
            oauth_client_secret: None,
            status: "pending_auth",
            source: Some("channel_onboarding"),
            source_id: Some(&connection),
        },
    )
    .await?;
    // Pin provenance before OAuth initiation so legacy BYO credentials cannot override this app.
    crate::services::service_history::collection::<UserApiKey>(
        db,
        crate::models::user_api_key::COLLECTION_NAME,
    )
    .update_one(
        doc! { "_id": &key.id, "user_id": owner },
        doc! { "$set": { "credential_source": "platform" } },
    )
    .await?;
    let scopes = if adapter.platform_id() == "x" {
        super::channel_adapters::x::PUBLIC_SCOPES
    } else {
        required_scopes
    }
    .iter()
    .map(|s| s.to_string())
    .collect::<Vec<_>>();
    let result = super::user_token_service::initiate_oauth_connect(
        db,
        keys,
        base_url,
        actor,
        &provider.id,
        (actor != owner).then_some(owner),
        None,
        &[],
        Some(&scopes),
        Some(&connection),
        None,
        Some(crate::models::oauth_flow_kind::OAuthFlowKind::ChatConnect),
        None,
    )
    .await;
    match result {
        Ok(flow) => Ok(ConnectionStart {
            connection_id: key.id,
            authorization_url: flow.authorization_url,
            attempt_nonce: flow.attempt_nonce,
            state_id: flow.state_id,
            launch_proof: flow.launch_proof,
        }),
        Err(error) => {
            let _ = crate::services::service_history::collection::<UserApiKey>(
                db,
                crate::models::user_api_key::COLLECTION_NAME,
            )
            .delete_one(doc! { "_id": &key.id, "status": "pending_auth" })
            .await;
            Err(error)
        }
    }
}
