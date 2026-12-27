#![allow(dead_code)]

//! Channel bot lifecycle management service.
//!
//! Handles bot registration, webhook setup, token encryption/decryption,
//! listing, deletion, and platform-specific bot lookup.

use chrono::Utc;
use futures::TryStreamExt;
use mongodb::bson::doc;
use sha2::{Digest, Sha256};

use crate::config::AppConfig;
use crate::crypto::aes::EncryptionKeys;
use crate::errors::{AppError, AppResult};
use crate::models::channel_bot::{COLLECTION_NAME, ChannelBot};
use crate::models::channel_conversation::COLLECTION_NAME as CONVERSATIONS;
mod registration_replacement;
use crate::services::channel_platform::{
    BotCredentials, BotIdentity, PlatformAdapter, RegistrationDescriptor, RegistrationValues,
};

pub(crate) async fn resolve_bot_owner_for_write(
    db: &mongodb::Database,
    actor: &str,
    bot_id: &str,
) -> AppResult<(String, ChannelBot)> {
    let bot = get_bot(db, bot_id).await?;
    let access = super::org_service::resolve_owner_access(db, actor, &bot.user_id).await?;
    if !access.can_read() {
        return Err(AppError::ChannelBotNotFound(bot_id.to_string()));
    }
    if !access.can_write() {
        return Err(AppError::OrgRoleInsufficient(
            "you do not have permission to modify this channel bot".to_string(),
        ));
    }
    Ok((bot.user_id.clone(), bot))
}

/// A new bot or the owner's existing manager connection. Reused connections
/// require live verification and never return a webhook secret.
pub struct CreateBotResult {
    pub bot: ChannelBot,
    pub webhook_secret: String,
    pub reused: bool,
    pub setup_warning: Option<String>,
}

#[derive(Clone, Copy)]
pub enum SecretPatch<'a> {
    Unchanged,
    Clear,
    Set(&'a str),
}

/// Keep the human actor separate from the bot's personal or organization owner.
#[derive(Clone, Copy)]
pub struct UpdateBotAuthority<'a> {
    pub actor_id: &'a str,
    pub owner_id: &'a str,
}

pub struct UpdateBotParams<'a> {
    pub x_events: Option<&'a [crate::models::channel_bot::XChannelEvent]>,
    pub bot_token: Option<&'a str>,
    pub label: Option<&'a str>,
    pub verification_token: Option<&'a str>,
    pub encrypt_key: SecretPatch<'a>,
    pub app_id: Option<&'a str>,
    pub app_secret: Option<&'a str>,
}

impl<'a> UpdateBotParams<'a> {
    pub fn fields(&self) -> RegistrationValues<'a> {
        RegistrationValues(
            [
                ("bot_token", self.bot_token),
                ("app_id", self.app_id),
                ("app_secret", self.app_secret),
                ("verification_token", self.verification_token),
                (
                    "encrypt_key",
                    match self.encrypt_key {
                        SecretPatch::Unchanged => None,
                        SecretPatch::Clear => Some(""),
                        SecretPatch::Set(value) => Some(value),
                    },
                ),
            ]
            .into_iter()
            .filter_map(|(key, value)| value.map(|value| (key, value)))
            .collect(),
        )
    }
}

async fn maybe_rebuild_bot_token(
    encryption_keys: &EncryptionKeys,
    http_client: &reqwest::Client,
    adapter: &dyn PlatformAdapter,
    bot: &ChannelBot,
    params: &UpdateBotParams<'_>,
) -> AppResult<Option<Vec<u8>>> {
    let fields = params.fields();
    if !adapter
        .registration()
        .token_fields
        .iter()
        .any(|field| fields.get(field).is_some())
    {
        return Ok(None);
    }
    let current = decrypt_bot_token(encryption_keys, bot).await?;
    let Some(token) = adapter.updated_token(&current, &fields)? else {
        return Ok(None);
    };
    adapter
        .verify_bot_token(
            http_client,
            &BotCredentials {
                billing: None,
                token: &token,
                platform_bot_id: Some(&bot.platform_bot_id),
                platform_secrets: None,
            },
        )
        .await
        .map_err(|error| adapter.updated_token_error(error))?;
    Ok(Some(
        super::channel_bot_record::encrypt(
            encryption_keys,
            &bot.id,
            &bot.user_id,
            "bot_token_encrypted",
            &token,
        )
        .await?,
    ))
}

async fn write_registration_fields(
    keys: &EncryptionKeys,
    bot: &ChannelBot,
    descriptor: &RegistrationDescriptor,
    fields: &RegistrationValues<'_>,
    set: &mut bson::Document,
    unset: &mut bson::Document,
) -> AppResult<()> {
    for field in descriptor.all_fields() {
        // Token construction and verification are handled by the adapter.
        if field.name == "bot_token" || field.storage.is_empty() {
            continue;
        }
        if let Some(value) = fields.get(field.name) {
            if field.secret {
                // The shared record update authors the replacement marker
                // atomically with its ciphertext and continuity generation.
                unset.insert(format!("secret_context_versions.{}", field.storage), "");
            }
            if value.is_empty() && field.clearable {
                unset.insert(field.storage, "");
            } else if field.secret {
                set.insert(
                    field.storage,
                    bson::Binary {
                        subtype: bson::spec::BinarySubtype::Generic,
                        bytes: super::channel_bot_record::encrypt(
                            keys,
                            &bot.id,
                            &bot.user_id,
                            field.storage,
                            value,
                        )
                        .await?,
                    },
                );
            } else {
                set.insert(field.storage, value);
            }
        }
    }
    Ok(())
}

/// Register a channel bot or recover the owner's existing manager connection.
///
/// A `None` label uses the platform-reported bot name (display name, then
/// username). Verifies the token with the platform, encrypts it, generates a webhook
/// secret, and inserts a new bot in `pending` status. The caller must follow up
/// with [`register_webhook`] for a new bot or [`verify_telegram_bot`] for a reused
/// manager connection to activate it.
#[allow(clippy::too_many_arguments)]
pub async fn create_bot(
    db: &mongodb::Database,
    config: &AppConfig,
    encryption_keys: &EncryptionKeys,
    http_client: &reqwest::Client,
    adapter: &dyn PlatformAdapter,
    user_id: &str,
    label: Option<&str>,
    fields: &RegistrationValues<'_>,
) -> AppResult<CreateBotResult> {
    create_bot_linked(
        db,
        config,
        encryption_keys,
        http_client,
        adapter,
        user_id,
        user_id,
        label,
        fields,
        None,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn create_bot_linked(
    db: &mongodb::Database,
    config: &AppConfig,
    encryption_keys: &EncryptionKeys,
    http_client: &reqwest::Client,
    adapter: &dyn PlatformAdapter,
    actor_id: &str,
    user_id: &str,
    label: Option<&str>,
    fields: &RegistrationValues<'_>,
    link_claim: Option<&super::channel_connect_link_service::Claim>,
    proof_state: Option<&crate::AppState>,
) -> AppResult<CreateBotResult> {
    let descriptor = adapter.registration();
    if descriptor.managed_only {
        return Err(AppError::ValidationError(
            descriptor.managed_only_message.to_string(),
        ));
    }
    descriptor.validate(fields, false)?;
    let label_error =
        || AppError::ValidationError("Label must be between 1 and 200 characters".to_string());
    if label.is_some_and(|label| label.is_empty() || label.len() > 200) {
        return Err(label_error());
    }

    let effective_token = adapter.registration_token(fields)?;
    if proof_state.is_some() && registration_replacement::supported(adapter.platform_id()) {
        let limiter = crate::mw::rate_limit::PerKeyRateLimiter::with_db(
            db.clone(),
            "channel_bot_live_registration",
            20,
            60,
        );
        if !limiter.check_shared(actor_id).await? {
            return Err(AppError::RateLimited);
        }
    }
    let identity = adapter
        .verify_bot_token(
            http_client,
            &BotCredentials {
                billing: None,
                token: &effective_token,
                platform_bot_id: descriptor.identity(fields),
                platform_secrets: None,
            },
        )
        .await?;
    // A tracked request can also create an interactions-only bot. Only a NyxBot
    // chat setup watch requires Gateway intents before the form is completed;
    // regular registration still succeeds and returns a setup warning when off.
    let mut setup_warning = None;
    if adapter.platform_id() == "discord" {
        let watched_chat = if let Some(claim) = link_claim {
            db.collection::<bson::Document>(crate::models::nyxbot_channel::WATCHES_COLLECTION_NAME)
                .find_one(doc! {"user_id": actor_id, "kind": "channel_bot", "status": "pending", "platform":"discord",
                    "connect_link_id": &claim.link.id})
                .projection(doc! {"_id": 1})
                .await?
                .is_some()
        } else {
            false
        };
        if watched_chat {
            let link_id = &link_claim.expect("watched link claim").link.id;
            if !super::nyxbot_gateway_source::message_content_enabled(
                link_id,
                &identity.platform_bot_id,
                &effective_token,
            )
            .await
            .map_err(|_| {
                AppError::ChannelPlatformError(
                    "Could not verify the Discord application's Message Content Intent. Try again."
                        .into(),
                )
            })? {
                return Err(AppError::ValidationError(
                    super::nyxbot_gateway_source::MESSAGE_CONTENT_SETUP.into(),
                ));
            }
        } else {
            let checked = {
                #[cfg(test)]
                {
                    let base = link_claim
                        .and_then(|claim| {
                            super::nyxbot_gateway_source::TEST_DISCORD_BASES
                                .lock()
                                .unwrap()
                                .get(&claim.link.id)
                                .cloned()
                        })
                        .or_else(|| adapter.test_api_base().map(str::to_owned))
                        .unwrap_or_else(|| "https://discord.com/api/v10".into());
                    super::nyxbot_gateway_source::message_content_enabled_at(
                        &base,
                        &identity.platform_bot_id,
                        &effective_token,
                    )
                    .await
                }
                #[cfg(not(test))]
                {
                    super::nyxbot_gateway_source::message_content_enabled_at(
                        "https://discord.com/api/v10",
                        &identity.platform_bot_id,
                        &effective_token,
                    )
                    .await
                }
            };
            if matches!(checked, Ok(false)) {
                setup_warning =
                    Some(super::nyxbot_gateway_source::MESSAGE_CONTENT_REGISTRATION_WARNING.into());
            }
        }
    }
    let label = match label {
        Some(label) => label.to_string(),
        None => default_label(&identity).ok_or_else(label_error)?,
    };

    let mut created = persist_verified_bot(
        db,
        config,
        encryption_keys,
        adapter,
        Some(actor_id),
        user_id,
        &label,
        fields,
        &effective_token,
        identity,
        None,
        None,
        link_claim,
        proof_state,
    )
    .await?;
    created.setup_warning = setup_warning;
    Ok(created)
}

/// Label derived from the platform's bot identity, bounded to the API limit.
pub(crate) fn default_label(identity: &BotIdentity) -> Option<String> {
    let name = identity
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or_else(|| Some(identity.platform_bot_username.trim()).filter(|name| !name.is_empty()))?;
    let end = name
        .char_indices()
        .map(|(index, ch)| index + ch.len_utf8())
        .take_while(|end| *end <= 128)
        .last()
        .unwrap_or(0);
    Some(name[..end].to_string())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn persist_verified_bot(
    db: &mongodb::Database,
    config: &AppConfig,
    encryption_keys: &EncryptionKeys,
    adapter: &dyn PlatformAdapter,
    actor_id: Option<&str>,
    user_id: &str,
    label: &str,
    fields: &RegistrationValues<'_>,
    effective_token: &str,
    identity: BotIdentity,
    managed: Option<(&str, &crate::models::channel_bot::ManagedBotSetup)>,
    connection: Option<(&str, &super::channel_platform::PollOutcome)>,
    link_claim: Option<&super::channel_connect_link_service::Claim>,
    proof_state: Option<&crate::AppState>,
) -> AppResult<CreateBotResult> {
    let descriptor = adapter.registration();
    let BotIdentity {
        platform_bot_id,
        platform_bot_username,
        ..
    } = identity;

    // Check for duplicate platform bot
    let existing = db
        .collection::<ChannelBot>(COLLECTION_NAME)
        .find_one(doc! {
            "platform": adapter.platform_id(),
            "platform_bot_id": &platform_bot_id,
            "is_active": true,
        })
        .await?;

    let mut replacement = None;
    if let Some(existing) = existing.as_ref() {
        super::platform_bot_authority::require_personal_routes(db, &existing.id).await?;
        if link_claim.is_none()
            && managed.is_none()
            && connection.is_none()
            && adapter.platform_id() == "telegram"
            && existing.user_id == user_id
            && existing.credential_source == "telegram_manager"
        {
            return Ok(CreateBotResult {
                bot: existing.clone(),
                webhook_secret: String::new(),
                reused: true,
                setup_warning: None,
            });
        }
        if let (Some(state), Some(actor)) = (proof_state, actor_id)
            && link_claim.is_none()
            && managed.is_none()
            && connection.is_none()
            && registration_replacement::eligible(existing, user_id)
        {
            replacement = Some(std::sync::Arc::new(registration_replacement::Replacement {
                state: state.clone(),
                actor: actor.to_owned(),
                old: existing.clone(),
            }));
        } else {
            return Err(registration_replacement::conflict(adapter.platform_id()));
        }
    }

    let active_count = db
        .collection::<ChannelBot>(COLLECTION_NAME)
        .count_documents(doc! { "user_id": user_id, "is_active": true })
        .await?;
    if active_count >= u64::from(config.channel_relay_max_bots_per_user) {
        return Err(AppError::ChannelBotLimitReached(format!(
            "maximum of {} bots per user reached",
            config.channel_relay_max_bots_per_user
        )));
    }

    // Generate webhook secret: raw (hex-encoded random bytes) + SHA-256 hash
    let raw_secret = if descriptor.webhook_ingestion && connection.is_none() {
        crate::crypto::token::generate_random_token()
    } else {
        String::new()
    };
    let secret_hash = if descriptor.webhook_ingestion && connection.is_none() {
        hex::encode(Sha256::digest(raw_secret.as_bytes()))
    } else {
        String::new()
    };

    let id = link_claim
        .map(|claim| claim.link.id.clone())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let bot_token_encrypted = if connection.is_some() {
        Vec::new()
    } else {
        super::channel_bot_record::encrypt(
            encryption_keys,
            &id,
            user_id,
            "bot_token_encrypted",
            effective_token,
        )
        .await?
    };

    let now = Utc::now();
    let bot = ChannelBot {
        meta_binding: super::channel_adapters::meta::is_meta(adapter.platform_id()).then(|| {
            crate::models::channel_bot::MetaCredentialBinding {
                operator_suspended: false,
                grant_reconnect_required: false,
                provider_revoked: false,
                erasure_requested: false,
                grant_id: uuid::Uuid::new_v4().to_string(),
                authorized_at: Some(Utc::now()),
                events_since: None,
                generation: 1,
                grant_start_generation: 1,
                token_fingerprint: super::channel_adapters::meta::token_fingerprint(
                    effective_token,
                ),
                grant_actor_id: actor_id.unwrap_or(user_id).into(),
                grant_subject_id: String::new(),
                app_id: fields.get("app_id").unwrap_or_default().into(),
                exclusive_routing_verified: fields.get("verification_token") == Some("exclusive"),
                subscription: "pending".into(),
                next_reconcile_at: None,
                expires_at: None,
            }
        }),
        manager_instance: None,
        diagnostics: Default::default(),
        x_events: None,
        last_verification: None,
        ownership_version: 0,
        guest_access_v1: true,
        guest_access_v1_revision: 1,
        id: id.clone(),
        user_id: user_id.to_string(),
        platform: adapter.platform_id().to_string(),
        label: label.to_string(),
        credential_source: if connection.is_some() {
            "connection"
        } else if managed.is_some() {
            "platform"
        } else {
            "user"
        }
        .to_string(),
        connection_id: connection.map(|(id, _)| id.to_string()),
        poll_cursor: connection.and_then(|(_, outcome)| outcome.cursor.clone()),
        poll_lease_until: None,
        last_polled_at: connection.and_then(|(_, outcome)| outcome.cursor.as_ref().map(|_| now)),
        poll_backoff_until: connection
            .and_then(|(_, outcome)| outcome.backoff)
            .map(|d| now + chrono::Duration::seconds(d.as_secs().min(86400) as i64)),
        poll_error_count: 0,
        last_poll_notice: None,
        error: None,
        credential_continuity: None,
        secret_context_versions: Default::default(),
        registration_pin_encrypted: match managed {
            Some((pin, _)) => Some(
                super::channel_bot_record::encrypt(
                    encryption_keys,
                    &id,
                    user_id,
                    "registration_pin_encrypted",
                    pin,
                )
                .await?,
            ),
            None => None,
        },
        webhook_secret_encrypted: if managed.is_some() {
            Some(
                super::channel_bot_record::encrypt(
                    encryption_keys,
                    &id,
                    user_id,
                    "webhook_secret_encrypted",
                    &raw_secret,
                )
                .await?,
            )
        } else {
            None
        },
        managed_setup: managed.map(|(_, setup)| setup.clone()),
        bot_token_encrypted,
        platform_bot_id,
        platform_bot_username,
        webhook_registered: false,
        webhook_secret_hash: secret_hash,
        app_id: None,
        app_secret_encrypted: None,
        lark_verification_token_encrypted: None,
        lark_encrypt_key_encrypted: None,
        forward_url_encrypted: None,
        forward_origin: None,
        public_key: None,
        status: if !descriptor.webhook_ingestion || connection.is_some() {
            "active"
        } else if managed.is_some() {
            "pending_webhook"
        } else {
            "pending"
        }
        .to_string(),
        is_active: true,
        created_at: now,
        updated_at: now,
    };

    let mut document = bson::to_document(&bot)
        .map_err(|_| AppError::Internal("Unable to serialize channel bot".to_string()))?;
    write_registration_fields(
        encryption_keys,
        &bot,
        &descriptor,
        fields,
        &mut document,
        &mut doc! {},
    )
    .await?;
    let mut bot: ChannelBot = bson::from_document(document)
        .map_err(|_| AppError::Internal("Invalid channel bot storage fields".to_string()))?;
    super::channel_bot_record::mark_new(&mut bot, encryption_keys)?;
    let capacity = config.channel_relay_max_bots_per_user;
    if let Some(replacement) = replacement {
        let insert = Box::pin(insert_registered_bot_inner(
            db,
            &bot,
            capacity,
            None,
            None,
            None,
            None,
            Some(replacement.clone()),
        ));
        if bot.platform == "telegram" {
            super::telegram_new_service::with_operation(
                db,
                &format!("telegram-manager-identity:{}", bot.platform_bot_id),
                insert,
            )
            .await?;
        } else {
            insert.await?;
        }
        replacement.after_commit().await;
    } else {
        insert_registered_bot_linked(db, &bot, capacity, None, link_claim).await?;
    }
    let bot = get_bot(db, &bot.id).await?;

    Ok(CreateBotResult {
        reused: false,
        webhook_secret: if bot.credential_source == "telegram_manager" {
            String::new()
        } else {
            raw_secret
        },
        setup_warning: None,
        bot,
    })
}

#[allow(clippy::too_many_arguments)]
pub async fn create_managed_bot(
    db: &mongodb::Database,
    billing: &super::billing::BillingService,
    config: &AppConfig,
    keys: &EncryptionKeys,
    http: &reqwest::Client,
    adapter: &dyn PlatformAdapter,
    owner: &str,
    label: &str,
    input: &super::channel_managed::ManagedOnboardingInput,
    progress: &super::channel_managed::ManagedProgress,
) -> AppResult<CreateBotResult> {
    create_managed_bot_linked(
        db, billing, config, keys, http, adapter, owner, label, input, progress, None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn create_managed_bot_linked(
    db: &mongodb::Database,
    billing: &super::billing::BillingService,
    config: &AppConfig,
    keys: &EncryptionKeys,
    http: &reqwest::Client,
    adapter: &dyn PlatformAdapter,
    owner: &str,
    label: &str,
    input: &super::channel_managed::ManagedOnboardingInput,
    progress: &super::channel_managed::ManagedProgress,
    link_claim: Option<&super::channel_connect_link_service::Claim>,
) -> AppResult<CreateBotResult> {
    let managed = adapter
        .managed_onboarding()
        .ok_or_else(super::channel_managed::unavailable)?;
    let credential_descriptor = adapter
        .platform_credentials()
        .ok_or_else(super::channel_managed::unavailable)?;
    if managed.provider != credential_descriptor.provider {
        return Err(super::channel_managed::unavailable());
    }
    let row = super::platform_credential_service::load(db, &credential_descriptor).await?;
    if !super::platform_credential_service::configured(row.as_ref(), &credential_descriptor) {
        return Err(super::channel_managed::unavailable());
    }
    if label.trim().is_empty() || label.len() > 128 {
        return Err(AppError::ValidationError(
            "Label must be between 1 and 128 characters".to_string(),
        ));
    }
    let active_count = db
        .collection::<ChannelBot>(COLLECTION_NAME)
        .count_documents(doc! { "user_id": owner, "is_active": true })
        .await?;
    if active_count >= u64::from(config.channel_relay_max_bots_per_user) {
        return Err(AppError::ChannelBotLimitReached(format!(
            "maximum of {} bots per user reached",
            config.channel_relay_max_bots_per_user
        )));
    }
    if let super::channel_platform::CredentialResolution::OAuthConnection {
        provider_slug,
        required_scopes,
    } = adapter.credential_resolution()
    {
        let connection_id = input.get("connection_id")?;
        let token = super::channel_credentials::connection_token(
            db,
            keys,
            owner,
            connection_id,
            provider_slug,
            required_scopes,
        )
        .await?;
        let platform =
            super::platform_credential_service::load_decrypted(db, keys, &credential_descriptor)
                .await?;
        if !adapter.connection_webhook_configured(&platform) {
            super::channel_billing_service::require_webhooks(config, adapter.platform_id())?;
        }
        progress.stage("verifying");
        let channel_billing = super::channel_billing_service::ChannelBilling::for_owner(
            db,
            billing,
            adapter.platform_id(),
            owner,
            None,
        );
        let mut credentials = BotCredentials::from(token.as_str());
        credentials.billing = channel_billing.as_ref();
        let identity = adapter.verify_bot_token(http, &credentials).await?;
        let outcome = if adapter.connection_webhook_configured(&platform) {
            super::channel_platform::PollOutcome {
                messages: vec![],
                cursor: None,
                backoff: None,
                notice: None,
            }
        } else {
            super::channel_billing_service::require_webhooks(config, adapter.platform_id())?;
            let outcome = adapter
                .poll_inbound(
                    http,
                    &BotCredentials {
                        billing: None,
                        token: &token,
                        platform_bot_id: Some(&identity.platform_bot_id),
                        platform_secrets: None,
                    },
                    None,
                )
                .await?;
            if outcome.cursor.is_none() {
                return Err(AppError::ChannelPlatformError(
                    "Initial channel poll was rate limited; retry after the provider's reset"
                        .to_string(),
                ));
            }
            outcome
        };
        let created = persist_verified_bot(
            db,
            config,
            keys,
            adapter,
            Some(owner),
            owner,
            label,
            &RegistrationValues::default(),
            "",
            identity,
            None,
            Some((connection_id, &outcome)),
            link_claim,
            None,
        )
        .await?;
        progress.stage("subscribing");
        if super::channel_connection_webhook_service::configure(
            db,
            billing,
            keys,
            http,
            adapter,
            &created.bot,
            &config.base_url,
        )
        .await
        .is_err()
            && !billing.billing_enabled()
        {
            db.collection::<ChannelBot>(COLLECTION_NAME).update_one(
                    doc! {"_id": &created.bot.id, "is_active": true, "status": "active"},
                    doc! {"$set": {"error": "Webhook setup did not complete. Polling remains enabled; select Verify to retry webhook setup."}},
            ).await?;
        }
        return Ok(CreateBotResult {
            bot: get_bot(db, &created.bot.id).await?,
            webhook_secret: created.webhook_secret,
            reused: created.reused,
            setup_warning: created.setup_warning,
        });
    }
    let platform =
        super::platform_credential_service::load_decrypted(db, keys, &credential_descriptor)
            .await?;
    progress.stage("exchanging");
    let result = adapter
        .complete_managed_onboarding(http, &platform, input)
        .await?;
    let fields = RegistrationValues(
        result
            .fields
            .iter()
            .map(|(key, value)| (*key, value.as_str()))
            .collect(),
    );
    let created = persist_verified_bot(
        db,
        config,
        keys,
        adapter,
        Some(owner),
        owner,
        label,
        &fields,
        &result.token,
        result.identity,
        Some((&result.registration_pin, &result.setup)),
        None,
        link_claim,
        None,
    )
    .await?;
    let webhook_url = format!(
        "{}/api/v1/webhooks/channel/{}/{}",
        config.base_url,
        adapter.platform_id(),
        created.bot.id
    );
    let credentials = BotCredentials {
        billing: None,
        token: &result.token,
        platform_bot_id: Some(&created.bot.platform_bot_id),
        platform_secrets: Some(&platform),
    };
    let setup = adapter
        .setup_managed_bot(
            http,
            &credentials,
            &created.bot,
            &webhook_url,
            &created.webhook_secret,
            &result.registration_pin,
            progress,
        )
        .await?;
    store_managed_setup(db, &created.bot.id, &setup).await?;
    Ok(CreateBotResult {
        bot: get_bot(db, &created.bot.id).await?,
        webhook_secret: created.webhook_secret,
        reused: created.reused,
        setup_warning: created.setup_warning,
    })
}

/// All registration paths serialize the identity and owner-limit check with
/// insertion. Telegram's manual and managed variants share one remote identity.
pub(crate) async fn insert_registered_bot(
    db: &mongodb::Database,
    bot: &ChannelBot,
    capacity: u32,
    telegram_request_revision: Option<i64>,
) -> AppResult<()> {
    insert_registered_bot_linked(db, bot, capacity, telegram_request_revision, None).await
}

pub(crate) async fn insert_registered_bot_linked(
    db: &mongodb::Database,
    bot: &ChannelBot,
    capacity: u32,
    telegram_request_revision: Option<i64>,
    link_claim: Option<&super::channel_connect_link_service::Claim>,
) -> AppResult<()> {
    if matches!(bot.platform.as_str(), "telegram" | "telegram-new") {
        super::telegram_new_service::with_operation(
            db,
            &format!("telegram-manager-identity:{}", bot.platform_bot_id),
            insert_registered_bot_inner(
                db,
                bot,
                capacity,
                telegram_request_revision,
                link_claim,
                None,
                None,
                None,
            ),
        )
        .await
    } else {
        insert_registered_bot_inner(
            db,
            bot,
            capacity,
            telegram_request_revision,
            link_claim,
            None,
            None,
            None,
        )
        .await
    }
}

pub(crate) async fn insert_approved_telegram_bot(
    db: &mongodb::Database,
    bot: &ChannelBot,
    capacity: u32,
    request: &crate::models::telegram_bot_request::TelegramBotRequest,
) -> AppResult<()> {
    super::telegram_new_service::with_operation(
        db,
        &format!("telegram-manager-identity:{}", bot.platform_bot_id),
        insert_registered_bot_inner(
            db,
            bot,
            capacity,
            Some(request.revision),
            None,
            Some(request),
            None,
            None,
        ),
    )
    .await
}

pub(crate) async fn insert_meta_bot(
    db: &mongodb::Database,
    bot: &ChannelBot,
    capacity: u32,
    session: &crate::models::channel_meta::OAuthSession,
) -> AppResult<()> {
    insert_registered_bot_inner(db, bot, capacity, None, None, None, Some(session), None).await
}

#[allow(clippy::too_many_arguments)]
async fn insert_registered_bot_inner(
    db: &mongodb::Database,
    bot: &ChannelBot,
    capacity: u32,
    telegram_request_revision: Option<i64>,
    link_claim: Option<&super::channel_connect_link_service::Claim>,
    captured_request: Option<&crate::models::telegram_bot_request::TelegramBotRequest>,
    meta_session: Option<&crate::models::channel_meta::OAuthSession>,
    replacement: Option<std::sync::Arc<registration_replacement::Replacement>>,
) -> AppResult<()> {
    use super::api_key_mutation_service::{map_transaction_error, transaction_result};
    use crate::models::platform_settings::{COLLECTION_NAME as SETTINGS, PLATFORM_SETTINGS_ID};
    use crate::models::telegram_bot_request::{COLLECTION_NAME as REQUESTS, MANAGED_BOTS};
    db.collection::<bson::Document>(SETTINGS)
        .update_one(
            doc! {"_id": PLATFORM_SETTINGS_ID},
            doc! {"$setOnInsert": {"channel_bot_registration_revision": 0_i64}},
        )
        .upsert(true)
        .await?;
    let mut session = db.client().start_session().await?;
    let db = db.clone();
    let mut bot = bot.clone();
    let link_claim = link_claim.cloned();
    let captured_request = captured_request.cloned();
    let meta_session = meta_session.cloned();
    session.start_transaction().and_run2(async move |session| {
        let operation: AppResult<()> = async {
            super::channel_signing_migration::registration_fence(&db, session).await?;
            let approved_setup = if let Some(request) = &captured_request {
                super::platform_provisioning_service::fence_request(&db, request, true, session).await?
            } else {
                if db.collection::<bson::Document>(crate::models::platform_installation::COLLECTION_NAME)
                    .find_one(super::platform_bot_authority::installation_filter(&bot.id, &bot.platform, &bot.platform_bot_id)).session(&mut *session).await?.is_some() {
                    return Err(AppError::Forbidden("This bot requires its reviewed setup authority".into()));
                }
                None
            };
            if let Some(meta) = &meta_session {
                super::channel_meta_service::MetaService::fence_installation_authority(
                    &db,
                    session,
                    &meta.actor_id,
                    &bot.user_id,
                    &bot.platform,
                    meta.reconnect_bot_id.is_none(),
                )
                .await?;
            } else if super::channel_adapters::meta::is_meta(&bot.platform) {
                let actor = bot
                    .meta_binding
                    .as_ref()
                    .map(|binding| binding.grant_actor_id.as_str())
                    .ok_or_else(|| AppError::Conflict("Missing Meta grant authority".into()))?;
                super::channel_meta_service::MetaService::fence_installation_authority(
                    &db,
                    session,
                    actor,
                    &bot.user_id,
                    &bot.platform,
                    true,
                )
                .await?;
            }
            if let Some(meta)=&meta_session {super::channel_meta_service::fence_setup_link(&db,session,meta).await?;}
            let bots = db.collection::<ChannelBot>(COLLECTION_NAME);
            if let Some(existing) = bots.find_one(doc! {"_id": &bot.id}).session(&mut *session).await? {
                if let Some(meta) = &meta_session {
                    let completed = db.collection::<bson::Document>(crate::models::channel_meta::SESSIONS).find_one(doc! {"_id":&meta.id,"actor_id":&meta.actor_id,"owner_id":&bot.user_id,"status":"completed","selected_asset_id":&bot.platform_bot_id,"bot_id":&bot.id}).session(&mut *session).await?;
                    if completed.is_some() && existing.platform == bot.platform && existing.user_id == bot.user_id && existing.platform_bot_id == bot.platform_bot_id { return Ok(()); }
                }
                if telegram_request_revision.is_some() && existing.is_active && existing.user_id == bot.user_id && existing.platform_bot_id == bot.platform_bot_id { return Ok(()); }
                return Err(AppError::Conflict("Bot registration already exists".into()));
            }
            if let Some(replacement) = &replacement {
                Box::pin(replacement.retire(&bot, session)).await?;
            }
            let platform = if matches!(bot.platform.as_str(), "telegram" | "telegram-new") { bson::Bson::Document(doc! {"$in": ["telegram", "telegram-new"]}) } else { bson::Bson::String(bot.platform.clone()) };
            if bots.find_one(doc! {"platform": platform, "platform_bot_id": &bot.platform_bot_id, "is_active": true}).session(&mut *session).await?.is_some() {
                return Err(registration_replacement::conflict(&bot.platform));
            }
            if db.collection::<bson::Document>(crate::models::platform_bot_config::COLLECTION_NAME)
                .find_one(super::platform_bot_authority::profile_filter(&bot.id, &bot.platform, &bot.platform_bot_id)).session(&mut *session).await?.is_some() {
                return Err(AppError::Forbidden("Platform manager registration is controlled through platform configuration".into()));
            }
            if matches!(bot.platform.as_str(), "telegram" | "telegram-new") && let Some(manager) = db.collection::<crate::models::platform_credential::PlatformCredential>(crate::models::platform_credential::COLLECTION_NAME).find_one(doc! {"provider": {"$in":["telegram-new".to_owned(), format!("telegram-new/{}", &bot.platform_bot_id)]}, "fields.manager_bot_id": &bot.platform_bot_id}).session(&mut *session).await? {
                if replacement.is_some() || bot.platform != "telegram" || manager.fields.get("webhook_ready").map(String::as_str) != Some("true") {
                    return Err(AppError::Conflict("Save the Telegram manager configuration successfully before connecting it with Telegram bot token.".into()));
                }
                bot.credential_source = "telegram_manager".into();
                bot.manager_instance = (manager.provider != "telegram-new").then(|| bot.platform_bot_id.parse().ok()).flatten();
                bot.bot_token_encrypted.clear();
                bot.secret_context_versions.remove("bot_token_encrypted");
                bot.webhook_secret_hash.clear();
            }
            if bots.count_documents(doc! {"user_id": &bot.user_id, "is_active": true}).session(&mut *session).await? >= u64::from(capacity) {
                return Err(AppError::ChannelBotLimitReached(format!("maximum of {capacity} bots per owner reached")));
            }
            if let Some(revision) = telegram_request_revision {
                let request = db.collection::<crate::models::telegram_bot_request::TelegramBotRequest>(REQUESTS).find_one_and_update(
                    doc! {"_id": &bot.id, "owner_user_id": &bot.user_id, "revision": revision, "status": "ready", "active": true, "expires_at": {"$gt": bson::DateTime::now()}},
                    doc! {"$set": {"status": "provisioning"}, "$inc": {"revision": 1}},
                ).session(&mut *session).await?.ok_or_else(|| AppError::Conflict("The Telegram approval expired or changed. Refresh the request.".into()))?;
                let gate = db.collection::<bson::Document>(MANAGED_BOTS).update_one(
                    doc! {"manager_bot_id": request.manager_bot_id, "telegram_bot_id": request.telegram_bot_id, "telegram_user_id": request.telegram_user_id, "revision": request.manager_revision, "observation_id": &request.observation_id, "retired": {"$ne": true}},
                    doc! {"$inc": {"claim_revision": 1_i64}, "$set": {"retired": true}},
                ).session(&mut *session).await?;
                if gate.matched_count != 1 { return Err(AppError::Conflict("Telegram management changed after consent. Start a fresh connection request.".into())); }
            }
            if bot.credential_source == "connection" {
                let connection_id = bot.connection_id.as_deref().ok_or_else(|| {
                    AppError::ValidationError(
                        "Connection-backed bot is missing its OAuth credential".into(),
                    )
                })?;
                let fenced = crate::services::service_history::mutation::fence_backing_reference(
                    &db,
                    crate::models::user_api_key::COLLECTION_NAME,
                    connection_id,
                    &bot.user_id,
                    &mut *session,
                )
                .await?;
                if !fenced {
                    return Err(AppError::NotFound(
                        "Connected OAuth credential not found".into(),
                    ));
                }
            }
            if let Some(claim) = &link_claim {
                super::channel_connect_link_service::associate(&db, &mut *session, claim, &bot).await?;
            } else if telegram_request_revision.is_some() {
                super::channel_connect_link_service::associate_telegram(&db, &mut *session, &bot).await?;
            }
            if let Some(meta)=&meta_session {
                let binding=bot.meta_binding.as_ref().ok_or_else(||AppError::Conflict("Missing Meta grant authority".into()))?;
                super::channel_meta_service::fence_grant_in_session(&db,session,&bot.platform,&binding.app_id,&binding.grant_subject_id,meta.created_at).await?;
            }
            let mut inserted = bot.clone();
            if !inserted.secret_context_versions.is_empty() && inserted.credential_continuity.is_none() {
                super::channel_credential_continuity::initialize(&mut inserted)?;
            }
            if let Some(value) = super::channel_signing_migration::capture_attachment(&db,session,&inserted).await? {
                inserted.credential_continuity = Some(value);
            }
            bots.insert_one(&inserted).session(&mut *session).await?;
            if super::channel_adapters::meta::is_meta(&bot.platform) {
                super::channel_meta_service::scopes::ensure_current(&db,session,&inserted,true).await?;
            }
            if let Some(meta) = &meta_session {
                let done = db.collection::<bson::Document>(crate::models::channel_meta::SESSIONS).update_one(
                    doc! {"_id":&meta.id,"actor_id":&meta.actor_id,"owner_id":&bot.user_id,"status":"installing","selected_asset_id":&bot.platform_bot_id,"bot_id":&bot.id,"expires_at":{"$gt":bson::DateTime::now()}},
                    doc! {"$set":{"status":"completed","expires_at":bson::DateTime::from_chrono(Utc::now()+chrono::Duration::hours(2))},"$unset":{
                            "assets_encrypted":"",
                            "assets_context_version":"",
                        }},
                ).session(&mut *session).await?;
                if done.matched_count != 1 { return Err(AppError::Conflict("Meta connection claim changed".into())); }
                if let Some(link_id)=&meta.connect_link_id {
                    let associated=db.collection::<bson::Document>(crate::models::channel_connect_link::COLLECTION_NAME).update_one(
                        doc! {"_id":link_id,"status":"pending","connection_id":&meta.id,"user_id":&bot.user_id,"platform":&bot.platform,"bot_id":null},
                        doc! {"$set":{"bot_id":&bot.id}},
                    ).session(&mut *session).await?;
                    if associated.matched_count!=1 {return Err(AppError::Conflict("Tracked setup changed".into()));}
                }
            }
            if let Some(setup) = approved_setup {
                let installation = db.collection::<bson::Document>(crate::models::platform_installation::COLLECTION_NAME)
                    .find_one(doc! {"setup_id": &setup.id, "channel_bot_id": &bot.id}).session(&mut *session).await?
                    .ok_or_else(|| AppError::Conflict("Installation authority disappeared".into()))?;
                db.collection::<bson::Document>(COLLECTION_NAME).update_one(doc! {"_id": &bot.id},
                    doc! {"$set": {"platform_installation_id": installation.get_str("_id").map_err(|_| AppError::Conflict("Installation authority is invalid".into()))?}}).session(&mut *session).await?;
            }
            Ok(())
        }.await;
        transaction_result(operation)
    }).await.map_err(map_transaction_error)
}

pub async fn store_managed_setup(
    db: &mongodb::Database,
    bot_id: &str,
    setup: &crate::models::channel_bot::ManagedBotSetup,
) -> AppResult<()> {
    let setup = bson::to_bson(setup)
        .map_err(|_| AppError::Internal("Unable to serialize managed setup".to_string()))?;
    db.collection::<ChannelBot>(COLLECTION_NAME)
        .update_one(
            doc! { "_id": bot_id },
            doc! { "$set": { "managed_setup": setup, "updated_at": bson::DateTime::now() } },
        )
        .await?;
    Ok(())
}

pub async fn reconnect_bot(
    db: &mongodb::Database,
    billing: &super::billing::BillingService,
    keys: &EncryptionKeys,
    http: &reqwest::Client,
    adapter: &dyn PlatformAdapter,
    bot: &ChannelBot,
    connection_id: &str,
) -> AppResult<()> {
    super::channel_connection_webhook_service::serialized(
        db,
        adapter.platform_id(),
        reconnect_bot_inner(db, billing, keys, http, adapter, bot, connection_id),
    )
    .await
}

async fn reconnect_bot_inner(
    db: &mongodb::Database,
    billing: &super::billing::BillingService,
    keys: &EncryptionKeys,
    http: &reqwest::Client,
    adapter: &dyn PlatformAdapter,
    bot: &ChannelBot,
    connection_id: &str,
) -> AppResult<()> {
    let super::channel_platform::CredentialResolution::OAuthConnection {
        provider_slug,
        required_scopes,
    } = adapter.credential_resolution()
    else {
        return Err(super::channel_managed::unavailable());
    };
    if !bot.is_active || bot.credential_source != "connection" {
        return Err(super::channel_managed::unavailable());
    }
    let required_scopes =
        if bot.platform == "x" && super::channel_adapters::x::public_events_enabled(bot) {
            super::channel_adapters::x::PUBLIC_SCOPES
        } else {
            required_scopes
        };
    let token = super::channel_credentials::connection_token(
        db,
        keys,
        &bot.user_id,
        connection_id,
        provider_slug,
        required_scopes,
    )
    .await?;
    let channel_billing =
        super::channel_billing_service::ChannelBilling::for_bot(db, billing, bot, None);
    let mut credentials = BotCredentials::from(token.as_str());
    credentials.billing = channel_billing.as_ref();
    let identity = adapter.verify_bot_token(http, &credentials).await?;
    if identity.platform_bot_id != bot.platform_bot_id {
        return Err(AppError::ValidationError(
            "Reconnect the same platform account to preserve its conversation routes".to_string(),
        ));
    }
    let (cursor, backoff, last_polled_at) = if bot.webhook_registered
        || (bot.platform == "x"
            && (billing.billing_enabled()
                || super::channel_adapters::x::webhook_events_enabled(bot)))
    {
        (
            bot.poll_cursor.clone(),
            None,
            bot.last_polled_at.map(bson::DateTime::from_chrono),
        )
    } else if let Some(cursor) = &bot.poll_cursor {
        // Resume from the last committed event so DMs received during failure remain eligible.
        (
            Some(cursor.clone()),
            None,
            bot.last_polled_at.map(bson::DateTime::from_chrono),
        )
    } else {
        let outcome = adapter
            .poll_inbound(
                http,
                &BotCredentials {
                    billing: None,
                    token: &token,
                    platform_bot_id: Some(&identity.platform_bot_id),
                    platform_secrets: None,
                },
                None,
            )
            .await?;
        let cursor = outcome.cursor.ok_or_else(|| {
            AppError::ChannelPlatformError(
                "Initial channel poll was rate limited; retry later".to_string(),
            )
        })?;
        (Some(cursor), outcome.backoff, Some(bson::DateTime::now()))
    };
    let identity_username = identity.platform_bot_username;
    let connection_id = connection_id.to_string();
    let db = db.clone();
    let bot = bot.clone();
    let result = crate::services::service_history::transaction::run(&db.clone(), async move |transaction| {
        let operation: AppResult<()> = async {
            let session: &mut mongodb::ClientSession = transaction.into();
            let fenced = crate::services::service_history::mutation::fence_backing_reference(
                &db,
                crate::models::user_api_key::COLLECTION_NAME,
                &connection_id,
                &bot.user_id,
                session,
            )
            .await?;
            if !fenced {
                return Err(AppError::NotFound(
                    "Connected OAuth credential not found".into(),
                ));
            }
            let result = db.collection::<ChannelBot>(COLLECTION_NAME).update_one(
                doc! { "_id": &bot.id, "user_id": &bot.user_id, "is_active": true, "connection_id": &bot.connection_id, "poll_cursor": &bot.poll_cursor, "updated_at": bson::DateTime::from_chrono(bot.updated_at) },
                doc! { "$set": {
                    "connection_id": &connection_id, "platform_bot_username": &identity_username,
                    "poll_cursor": &cursor, "poll_lease_until": null, "poll_error_count": 0,
                    "poll_backoff_until": backoff.map(|d| bson::DateTime::from_chrono(Utc::now() + chrono::Duration::seconds(d.as_secs().min(86400) as i64))),
                    "last_polled_at": last_polled_at, "status": "active", "error": null, "updated_at": bson::DateTime::now(),
                } },
            ).session(&mut *session).await?;
            if result.matched_count == 0 {
                return Err(AppError::Conflict(
                    "Channel bot changed during reconnect; retry".to_string(),
                ));
            }
            super::channel_signing_migration::prepare_observed(&db,session,&bot.id).await?;
            Ok(())
        }.await;
        super::api_key_mutation_service::transaction_result(operation)
    }).await;
    result.map_err(super::api_key_mutation_service::map_transaction_error)
}

pub async fn reregister_managed_bot(
    db: &mongodb::Database,
    keys: &EncryptionKeys,
    http: &reqwest::Client,
    adapter: &dyn PlatformAdapter,
    bot: &ChannelBot,
) -> AppResult<()> {
    if bot.credential_source != "platform"
        || !bot.is_active
        || bot.status == "suspended"
        || bot.platform == "telegram-new"
    {
        return Err(super::channel_managed::unavailable());
    }
    let descriptor = adapter
        .platform_credentials()
        .ok_or_else(super::channel_managed::unavailable)?;
    let platform =
        super::platform_credential_service::load_decrypted(db, keys, &descriptor).await?;
    let token = decrypt_bot_token(keys, bot).await?;
    let pin_bytes =
        super::channel_registration::open_secret(keys, bot, "registration_pin_encrypted")
            .await?
            .ok_or_else(super::channel_managed::unavailable)?;
    let pin = std::str::from_utf8(&pin_bytes)
        .map_err(|_| AppError::Internal("Invalid registration PIN encoding".to_string()))?;
    let credentials = BotCredentials {
        billing: None,
        token: &token,
        platform_bot_id: Some(&bot.platform_bot_id),
        platform_secrets: Some(&platform),
    };
    let mut setup = bot
        .managed_setup
        .clone()
        .ok_or_else(super::channel_managed::unavailable)?;
    let result = adapter
        .reregister_managed_bot(http, &credentials, pin)
        .await;
    setup.registration = result
        .as_ref()
        .cloned()
        .unwrap_or_else(|_| "failed".to_string());
    store_managed_setup(db, &bot.id, &setup).await?;
    result.map(|_| ())
}

pub async fn repair_managed_bot(
    db: &mongodb::Database,
    config: &AppConfig,
    keys: &EncryptionKeys,
    http: &reqwest::Client,
    adapter: &dyn PlatformAdapter,
    bot: &ChannelBot,
) -> AppResult<crate::models::channel_bot::ManagedBotSetup> {
    if bot.credential_source != "platform"
        || !bot.is_active
        || bot.status == "suspended"
        || bot.platform == "telegram-new"
    {
        return Err(super::channel_managed::unavailable());
    }
    let descriptor = adapter
        .platform_credentials()
        .ok_or_else(super::channel_managed::unavailable)?;
    let platform =
        super::platform_credential_service::load_decrypted(db, keys, &descriptor).await?;
    let token = decrypt_bot_token(keys, bot).await?;
    let pin = super::channel_registration::open_secret(keys, bot, "registration_pin_encrypted")
        .await?
        .ok_or_else(super::channel_managed::unavailable)?;
    let pin = std::str::from_utf8(&pin)
        .map_err(|_| AppError::Internal("Invalid registration PIN encoding".to_string()))?;
    let credentials = BotCredentials {
        billing: None,
        token: &token,
        platform_bot_id: Some(&bot.platform_bot_id),
        platform_secrets: Some(&platform),
    };

    // Earlier managed rows held only the hash. Atomically install a reusable
    // encrypted token before Meta can perform the callback handshake.
    if bot.webhook_secret_encrypted.is_none() {
        let secret = zeroize::Zeroizing::new(crate::crypto::token::generate_random_token());
        let encrypted = super::channel_bot_record::encrypt(
            keys,
            &bot.id,
            &bot.user_id,
            "webhook_secret_encrypted",
            &secret,
        )
        .await?;
        let filter = doc! { "_id": &bot.id, "user_id": &bot.user_id, "is_active": true };
        let set = doc! {
            "webhook_secret_encrypted": bson::Binary { subtype: bson::spec::BinarySubtype::Generic, bytes: encrypted },
            "webhook_secret_hash": hex::encode(Sha256::digest(secret.as_bytes())),
            "updated_at": bson::DateTime::now(),
        };
        Box::pin(super::channel_credential_continuity::update_credentials(
            db,
            keys,
            adapter,
            bot,
            filter,
            set,
            doc! {},
        ))
        .await?;
    }
    let current = get_bot(db, &bot.id).await?;
    if current.user_id != bot.user_id || current.ownership_version != bot.ownership_version {
        return Err(super::channel_managed::unavailable());
    }
    let bot = current;
    if !bot.is_active {
        return Err(super::channel_managed::unavailable());
    }
    let verify_token =
        super::channel_registration::open_secret(keys, &bot, "webhook_secret_encrypted")
            .await?
            .ok_or_else(super::channel_managed::unavailable)?;
    let verify_token = std::str::from_utf8(&verify_token)
        .map_err(|_| AppError::Internal("Invalid webhook token encoding".to_string()))?;
    let webhook_url = format!(
        "{}/api/v1/webhooks/channel/{}/{}",
        config.base_url,
        adapter.platform_id(),
        bot.id
    );
    let setup = adapter
        .setup_managed_bot(
            http,
            &credentials,
            &bot,
            &webhook_url,
            verify_token,
            pin,
            &super::channel_managed::ManagedProgress::default(),
        )
        .await?;
    store_managed_setup(db, &bot.id, &setup).await?;
    Ok(setup)
}

pub fn update_bot<'a>(
    db: &'a mongodb::Database,
    encryption_keys: &'a EncryptionKeys,
    http_client: &'a reqwest::Client,
    adapter: &'a dyn PlatformAdapter,
    bot_id: &'a str,
    user_id: &'a str,
    params: UpdateBotParams<'a>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = AppResult<ChannelBot>> + Send + 'a>> {
    update_bot_as_actor(
        db,
        encryption_keys,
        http_client,
        adapter,
        bot_id,
        UpdateBotAuthority {
            actor_id: user_id,
            owner_id: user_id,
        },
        params,
    )
}

/// Update a channel bot while retaining the acting principal separately from
/// the resource owner.  Manual organization-bot credential writes use this
/// entry point so the actor's live membership and administrator role are
/// fenced in the same transaction as the final CAS update.
pub fn update_bot_as_actor<'a>(
    db: &'a mongodb::Database,
    encryption_keys: &'a EncryptionKeys,
    http_client: &'a reqwest::Client,
    adapter: &'a dyn PlatformAdapter,
    bot_id: &'a str,
    authority: UpdateBotAuthority<'a>,
    params: UpdateBotParams<'a>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = AppResult<ChannelBot>> + Send + 'a>> {
    // Bound the caller's future size across nested lifecycle/ingress work.
    // This preserves the normal executor stack and all existing effect fences.
    Box::pin(update_bot_serialized(
        db,
        encryption_keys,
        http_client,
        adapter,
        bot_id,
        authority,
        params,
    ))
}

async fn update_bot_serialized(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    http_client: &reqwest::Client,
    adapter: &dyn PlatformAdapter,
    bot_id: &str,
    authority: UpdateBotAuthority<'_>,
    params: UpdateBotParams<'_>,
) -> AppResult<ChannelBot> {
    if params.x_events.is_some() {
        return super::channel_connection_webhook_service::serialized(
            db,
            adapter.platform_id(),
            update_bot_inner(
                db,
                encryption_keys,
                http_client,
                adapter,
                bot_id,
                authority,
                params,
            ),
        )
        .await;
    }
    super::channel_retry_ingress::with_lifecycle(
        db,
        adapter.serializes_lifecycle(),
        bot_id,
        update_bot_inner(
            db,
            encryption_keys,
            http_client,
            adapter,
            bot_id,
            authority,
            params,
        ),
    )
    .await
}

async fn update_bot_inner(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    http_client: &reqwest::Client,
    adapter: &dyn PlatformAdapter,
    bot_id: &str,
    authority: UpdateBotAuthority<'_>,
    params: UpdateBotParams<'_>,
) -> AppResult<ChannelBot> {
    let UpdateBotAuthority { actor_id, owner_id } = authority;
    let bot = get_bot_for_user(db, bot_id, owner_id).await?;
    if bot.credential_source == "telegram_manager" && !params.fields().0.is_empty() {
        return Err(AppError::ValidationError(
            "Update this bot's token in Admin > Platform Credentials > Telegram — bot creation."
                .into(),
        ));
    }
    if matches!(bot.credential_source.as_str(), "platform" | "connection")
        && !params.fields().0.is_empty()
    {
        return Err(AppError::ValidationError(
            "Platform-managed credentials cannot be edited. Reconnect through managed onboarding."
                .to_string(),
        ));
    }
    if adapter.serializes_lifecycle() && !bot.is_active {
        return Err(AppError::ChannelBotInactive("Bot has been deleted".into()));
    }
    let mut set_doc = doc! {
        "updated_at": bson::DateTime::from_chrono(Utc::now()),
    };
    let mut unset_doc = doc! {};

    if let Some(events) = params.x_events {
        super::channel_adapters::x::validate_events(&bot.platform, events)?;
        if !bot.is_active || bot.credential_source != "connection" {
            return Err(AppError::ValidationError(
                "X event selection requires an active connected account".into(),
            ));
        }
        let descriptor = adapter
            .platform_credentials()
            .ok_or_else(super::channel_managed::unavailable)?;
        let platform =
            super::platform_credential_service::load_decrypted(db, encryption_keys, &descriptor)
                .await?;
        if !adapter.connection_webhook_configured(&platform) {
            return Err(AppError::ValidationError(
                "Configure X platform webhook credentials before selecting events".into(),
            ));
        }
        let mut proposed = bot.clone();
        proposed.x_events = Some(events.to_vec());
        let scopes = if super::channel_adapters::x::public_events_enabled(&proposed) {
            super::channel_adapters::x::PUBLIC_SCOPES
        } else {
            super::channel_adapters::x::REQUIRED_SCOPES
        };
        super::channel_credentials::connection_token(
            db,
            encryption_keys,
            &bot.user_id,
            bot.connection_id
                .as_deref()
                .ok_or_else(super::channel_managed::unavailable)?,
            "twitter",
            scopes,
        )
        .await?;
        set_doc.insert(
            "x_events",
            bson::to_bson(events)
                .map_err(|_| AppError::Internal("Unable to encode X events".into()))?,
        );
        let previous = super::channel_adapters::x::selected_events(&bot);
        if bot.webhook_registered
            && (previous.len() != events.len()
                || events.iter().any(|event| !previous.contains(event)))
        {
            // Selection is durable before remote reconciliation. Keep interrupted
            // changes eligible for subscription cleanup, including chat -> DM.
            set_doc.insert("status", "failed");
            set_doc.insert(
                "error",
                super::channel_connection_webhook_service::SETUP_PENDING_ERROR,
            );
        }
    }

    if let Some(label) = params.label {
        if label.is_empty() || label.len() > 200 {
            return Err(AppError::ValidationError(
                "Label must be between 1 and 200 characters".to_string(),
            ));
        }
        set_doc.insert("label", label);
    }

    let descriptor = adapter.registration();
    let fields = params.fields();
    descriptor.validate(&fields, true)?;
    let is_meta = super::channel_adapters::meta::is_meta(&bot.platform);
    if is_meta
        && let Some(confirmation) = params.verification_token
        && (confirmation != "exclusive" || params.bot_token.is_none())
    {
        return Err(AppError::ValidationError(
            "Submit the exclusive routing confirmation together with the replacement inbox token"
                .into(),
        ));
    }
    if !fields.0.is_empty() {
        unset_doc.insert("last_verification", "");
    }
    if adapter.serializes_lifecycle() && fields.get("app_secret").is_some() {
        set_doc.insert("status", "pending_webhook");
        set_doc.insert("webhook_registered", false);
    }

    write_registration_fields(
        encryption_keys,
        &bot,
        &descriptor,
        &fields,
        &mut set_doc,
        &mut unset_doc,
    )
    .await?;

    if is_meta && !fields.0.is_empty() {
        super::transaction_service::run_db_only(db, &(db, &bot), |tx, &(db, bot)| {
            Box::pin(super::channel_meta_service::scopes::fence_reconnect(
                db, tx, bot,
            ))
        })
        .await?;
    }
    let rebuilt_bot_token =
        maybe_rebuild_bot_token(encryption_keys, http_client, adapter, &bot, &params).await?;
    let meta_token_replacement = is_meta && rebuilt_bot_token.is_some();
    if let Some(bot_token_encrypted) = rebuilt_bot_token {
        unset_doc.insert("secret_context_versions.bot_token_encrypted", "");
        set_doc.insert(
            "bot_token_encrypted",
            bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes: bot_token_encrypted,
            },
        );
    }

    let meta_rotation = is_meta && !fields.0.is_empty();
    if meta_rotation {
        if meta_token_replacement && let Some(token) = params.bot_token {
            set_doc.insert(
                "meta_binding.token_fingerprint",
                super::channel_adapters::meta::token_fingerprint(token),
            );
        }
        let binding = bot.meta_binding.as_ref().ok_or_else(|| {
            AppError::Conflict("Meta inbox is missing credential authority".into())
        })?;
        let held = binding.operator_suspended || binding.subscription == "suspended";
        let needs_reconnect = binding.provider_revoked
            || binding.grant_reconnect_required
            || binding.subscription == "reconnect_required";

        if meta_token_replacement {
            if bot.credential_source != "platform" && !binding.exclusive_routing_verified {
                if params.verification_token != Some("exclusive") {
                    return Err(AppError::ValidationError("Confirm exclusive inbox routing with verification_token=exclusive together with the verified replacement token".into()));
                }
                set_doc.insert("meta_binding.exclusive_routing_verified", true);
            }
            set_doc.insert("meta_binding.grant_reconnect_required", false);
            set_doc.insert("meta_binding.provider_revoked", false);
            set_doc.insert(
                "meta_binding.events_since",
                bson::DateTime::from_chrono(Utc::now()),
            );
            set_doc.insert("error", bson::Bson::Null);
            set_doc.insert("diagnostics.last_webhook_error", bson::Bson::Null);
            set_doc.insert("diagnostics.subscription_state", bson::Bson::Null);
            if held {
                set_doc.insert("diagnostics.failure_reason", "meta_delivery_suspended");
            } else {
                set_doc.insert("diagnostics.failure_reason", bson::Bson::Null);
            }
        }
        let subscription = if held {
            "suspended"
        } else if meta_token_replacement {
            "pending"
        } else if needs_reconnect {
            "reconnect_required"
        } else {
            "pending"
        };
        set_doc.insert("meta_binding.subscription", subscription);
        set_doc.insert("meta_binding.next_reconcile_at", bson::DateTime::now());
        set_doc.insert(
            "status",
            if held {
                "suspended"
            } else if needs_reconnect && !meta_token_replacement {
                "failed"
            } else {
                "pending_webhook"
            },
        );
        set_doc.insert("webhook_registered", false);
    }
    let mut filter = doc! {"_id":bot_id,"user_id":owner_id};
    if !fields.0.is_empty() {
        filter.extend(super::channel_credential_continuity::physical_filter(&bot)?);
    }
    let changed = if is_meta {
        filter.insert("is_active", true);
        if !filter.contains_key("ownership_version") {
            filter.insert("ownership_version", bot.ownership_version);
        }
        filter.insert("platform_bot_id", &bot.platform_bot_id);
        filter.insert(
            "meta_binding.generation",
            bot.meta_binding.as_ref().map(|binding| binding.generation),
        );
        if meta_rotation {
            set_doc.insert(
                "meta_binding.generation",
                bot.meta_binding
                    .as_ref()
                    .ok_or_else(|| AppError::Conflict("Inbox grant is missing".into()))?
                    .generation
                    .checked_add(1)
                    .ok_or_else(|| AppError::Conflict("Inbox generation exhausted".into()))?,
            );
        }
        let context = (
            db.clone(),
            encryption_keys,
            adapter,
            actor_id.to_owned(),
            owner_id.to_owned(),
            bot.clone(),
            meta_rotation,
            filter,
            set_doc,
            unset_doc,
        );
        super::transaction_service::run_db_only(
            db,
            &context,
            |tx, (db, keys, adapter, actor, owner, bot, rotating, filter, set, unset)| {
                Box::pin(async move {
                    super::channel_meta_service::MetaService::fence_installation_authority(
                        db,
                        tx,
                        actor,
                        owner,
                        &bot.platform,
                        false,
                    )
                    .await?;
                    if *rotating {
                        super::channel_meta_service::scopes::fence_reconnect(db, tx, bot).await?;
                    }
                    super::channel_credential_continuity::update_credentials_in_session(
                        db,
                        tx,
                        keys,
                        *adapter,
                        bot,
                        filter.clone(),
                        set.clone(),
                        unset.clone(),
                    )
                    .await
                })
            },
        )
        .await?
    } else {
        Box::pin(super::channel_credential_continuity::update_credentials(
            db,
            encryption_keys,
            adapter,
            &bot,
            filter,
            set_doc,
            unset_doc,
        ))
        .await?
    };
    if !changed {
        return Err(AppError::Conflict(
            "Bot credentials or verification changed. Run verification again.".into(),
        ));
    }

    get_bot_for_user(db, bot_id, owner_id).await
}

pub fn webhook_url(base_url: &str, bot: &ChannelBot) -> String {
    let base = base_url.trim_end_matches('/');
    if bot.credential_source == "telegram_manager" {
        format!(
            "{base}/api/v1/webhooks/channel/telegram-new/manager{}",
            bot.manager_instance
                .map(|id| format!("/{id}"))
                .unwrap_or_default()
        )
    } else if (bot.platform == "x" && bot.credential_source == "connection")
        || (super::channel_adapters::meta::is_meta(&bot.platform)
            && bot.credential_source == "platform")
    {
        super::channel_connection_webhook_service::callback_url(base, &bot.platform)
    } else {
        format!("{base}/api/v1/webhooks/channel/{}/{}", bot.platform, bot.id)
    }
}

fn manager_channel_ready(
    bot: &ChannelBot,
    manager: Option<&crate::models::platform_credential::PlatformCredential>,
) -> bool {
    bot.platform == "telegram"
        && manager.is_some_and(|manager| {
            manager.fields.get("manager_bot_id") == Some(&bot.platform_bot_id)
                && manager.fields.get("webhook_ready").map(String::as_str) == Some("true")
        })
}

/// Project saved manager availability for responses without changing stored bots.
pub async fn apply_manager_configuration_status(
    db: &mongodb::Database,
    bots: &mut [ChannelBot],
) -> AppResult<()> {
    if !bots
        .iter()
        .any(|bot| bot.credential_source == "telegram_manager" && bot.is_active)
    {
        return Ok(());
    }
    for bot in bots {
        let manager = if bot.credential_source == "telegram_manager" {
            super::telegram_manager_registry::load(db, Some(&bot.platform_bot_id)).await?
        } else {
            None
        };
        if bot.credential_source == "telegram_manager"
            && bot.is_active
            && !manager_channel_ready(bot, manager.as_ref())
        {
            bot.status = "failed".into();
            bot.webhook_registered = false;
            bot.error = Some(super::telegram_new_admin::MANAGER_WEBHOOK_ERROR.into());
        }
    }
    Ok(())
}

/// Register the webhook URL with the platform and activate the bot.
///
/// The `webhook_secret` must be the raw secret returned from [`create_bot`].
#[allow(clippy::too_many_arguments)]
pub async fn register_webhook(
    db: &mongodb::Database,
    http_client: &reqwest::Client,
    adapter: &dyn PlatformAdapter,
    bot_id: &str,
    bot_token: &str,
    webhook_url: &str,
    webhook_secret: &str,
    config: &AppConfig,
) -> AppResult<()> {
    register_webhook_with_telegram_api(
        db,
        &super::telegram_new_api::TelegramApi::new(http_client),
        adapter,
        bot_id,
        bot_token,
        webhook_url,
        webhook_secret,
        config,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn register_webhook_with_telegram_api(
    db: &mongodb::Database,
    telegram_api: &super::telegram_new_api::TelegramApi<'_>,
    adapter: &dyn PlatformAdapter,
    bot_id: &str,
    bot_token: &str,
    webhook_url: &str,
    webhook_secret: &str,
    config: &AppConfig,
) -> AppResult<()> {
    if adapter.serializes_lifecycle() {
        return super::channel_retry_ingress::with_lifecycle(
            db,
            adapter.serializes_lifecycle(),
            bot_id,
            register_webhook_inner(
                db,
                telegram_api.http,
                adapter,
                bot_id,
                bot_token,
                webhook_url,
                webhook_secret,
            ),
        )
        .await;
    }
    let bot = get_bot(db, bot_id).await?;
    if bot.platform == "telegram" {
        return super::telegram_new_service::with_operation(
            db,
            &format!("telegram-manager-identity:{}", bot.platform_bot_id),
            async {
                let bot = get_bot(db, bot_id).await?;
                super::platform_bot_authority::require_personal_routes(db, bot_id).await?;
                ensure_telegram_webhook_owner(db, &bot).await?;
                if bot.credential_source != "telegram_manager" {
                    verify_telegram_token_identity(telegram_api.http, adapter, &bot, bot_token)
                        .await?;
                }
                register_telegram_webhook_locked(
                    db,
                    telegram_api,
                    adapter,
                    &bot,
                    bot_token,
                    webhook_url,
                    webhook_secret,
                    config,
                )
                .await
            },
        )
        .await;
    }
    adapter
        .register_webhook(telegram_api.http, bot_token, webhook_url, webhook_secret)
        .await?;
    store_webhook_registration(db, adapter, doc! { "_id": bot_id }).await
}

async fn is_telegram_manager_identity(db: &mongodb::Database, remote_id: &str) -> AppResult<bool> {
    let manager = super::telegram_manager_registry::load(db, Some(remote_id)).await?;
    Ok(manager.is_some_and(|manager| {
        manager.fields.get("manager_bot_id").map(String::as_str) == Some(remote_id)
    }))
}

async fn ensure_telegram_webhook_owner(db: &mongodb::Database, bot: &ChannelBot) -> AppResult<()> {
    if !bot.is_active {
        return Err(AppError::ChannelBotInactive("Bot has been deleted".into()));
    }
    if bot.credential_source != "telegram_manager"
        && is_telegram_manager_identity(db, &bot.platform_bot_id).await?
    {
        return Err(AppError::Conflict(
            "This Telegram identity is configured as the manager. Reconnect it as a manager channel.".into(),
        ));
    }
    Ok(())
}

async fn verify_telegram_token_identity(
    http: &reqwest::Client,
    adapter: &dyn PlatformAdapter,
    bot: &ChannelBot,
    token: &str,
) -> AppResult<()> {
    let identity = adapter
        .verify_bot_token(
            http,
            &BotCredentials {
                billing: None,
                token,
                platform_bot_id: Some(&bot.platform_bot_id),
                platform_secrets: None,
            },
        )
        .await?;
    if identity.platform_bot_id != bot.platform_bot_id {
        return Err(AppError::ValidationError(
            "Telegram token belongs to a different bot. Reconnect the channel with its own token."
                .into(),
        ));
    }
    Ok(())
}

// The identity lease covers the provider effect and its matching local secret/status.
#[allow(clippy::too_many_arguments)]
async fn register_telegram_webhook_locked(
    db: &mongodb::Database,
    telegram_api: &super::telegram_new_api::TelegramApi<'_>,
    adapter: &dyn PlatformAdapter,
    bot: &ChannelBot,
    bot_token: &str,
    webhook_url: &str,
    webhook_secret: &str,
    config: &AppConfig,
) -> AppResult<()> {
    if bot.credential_source == "telegram_manager" {
        let verification = async {
            let manager =
                super::telegram_manager_registry::load(db, Some(&bot.platform_bot_id)).await?;
            if !manager_channel_ready(bot, manager.as_ref()) {
                return Err(AppError::Conflict(
                    super::telegram_new_admin::MANAGER_WEBHOOK_ERROR.into(),
                ));
            }
            let webhook = telegram_api
                .call(bot_token, "getWebhookInfo", serde_json::json!({}))
                .await?;
            super::telegram_new_admin::validate_manager_webhook(&webhook, webhook_url, config)
        }
        .await;
        if let Err(error) = verification {
            mark_manager_channel_failed(db, &bot.id).await?;
            return Err(error);
        }
    } else {
        adapter
            .register_webhook(telegram_api.http, bot_token, webhook_url, webhook_secret)
            .await?;
    }
    let mut fields = doc! {
        "status": "active", "webhook_registered": true, "error": bson::Bson::Null,
        "updated_at": bson::DateTime::from_chrono(Utc::now()),
    };
    if bot.credential_source != "telegram_manager" {
        fields.insert(
            "webhook_secret_hash",
            hex::encode(Sha256::digest(webhook_secret.as_bytes())),
        );
    }
    let mut filter = doc! {
        "_id": &bot.id,
        "is_active": true,
        "credential_source": &bot.credential_source,
        "platform_bot_id": &bot.platform_bot_id,
    };
    if bot.credential_source == "user" {
        filter.insert(
            "credential_source",
            doc! { "$in": ["user", bson::Bson::Null] },
        );
    }
    let result = db
        .collection::<ChannelBot>(COLLECTION_NAME)
        .update_one(filter, doc! { "$set": fields })
        .await?;
    if result.matched_count == 0 {
        return Err(AppError::Conflict(
            "Telegram channel changed during verification. Try again.".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn verify_telegram_bot(
    db: &mongodb::Database,
    keys: &EncryptionKeys,
    telegram_api: &super::telegram_new_api::TelegramApi<'_>,
    adapter: &dyn PlatformAdapter,
    bot_id: &str,
    owner_id: &str,
    config: &AppConfig,
) -> AppResult<ChannelBot> {
    let bot = get_bot_for_user(db, bot_id, owner_id).await?;
    super::telegram_new_service::with_operation(
        db,
        &format!("telegram-manager-identity:{}", bot.platform_bot_id),
        async {
            let bot = get_bot_for_user(db, bot_id, owner_id).await?;
            ensure_telegram_webhook_owner(db, &bot).await?;
            let verified_token = async {
                let token = super::channel_credentials::resolve_bot_token(db, keys, adapter, &bot).await?;
                verify_telegram_token_identity(telegram_api.http, adapter, &bot, &token).await?;
                adapter.validate_stored_verification(&bot)?;
                Ok(token)
            }.await;
            let token = match verified_token {
                Ok(token) => token,
                Err(error) => {
                    if bot.credential_source == "telegram_manager" {
                        mark_manager_channel_failed(db, bot_id).await?;
                    }
                    return Err(error);
                }
            };
            let secret = if bot.credential_source == "telegram_manager" {
                String::new()
            } else {
                crate::crypto::token::generate_random_token()
            };
            if let Err(error) = register_telegram_webhook_locked(
                db, telegram_api, adapter, &bot, &token, &webhook_url(&config.base_url, &bot), &secret, config,
            ).await {
                if bot.credential_source == "telegram_manager" {
                    return Err(error);
                }
                db.collection::<ChannelBot>(COLLECTION_NAME).update_one(
                    doc! {"_id": bot_id, "is_active": true},
                    doc! {"$set": {"status": "failed", "webhook_registered": false, "updated_at": bson::DateTime::now()}},
                ).await?;
            }
            get_bot_for_user(db, bot_id, owner_id).await
        },
    ).await
}

async fn register_webhook_inner(
    db: &mongodb::Database,
    http_client: &reqwest::Client,
    adapter: &dyn PlatformAdapter,
    bot_id: &str,
    bot_token: &str,
    webhook_url: &str,
    webhook_secret: &str,
) -> AppResult<()> {
    let bot = get_bot(db, bot_id).await?;
    if !bot.is_active {
        return Err(AppError::ChannelBotInactive("Bot has been deleted".into()));
    }
    let setup = adapter
        .setup_bot_webhook(
            db,
            http_client,
            &bot,
            bot_token,
            webhook_url,
            webhook_secret,
        )
        .await;
    if let Err(error) = setup {
        if adapter.serializes_lifecycle() {
            db.collection::<ChannelBot>(COLLECTION_NAME).update_one(
                doc! { "_id": bot_id, "is_active": true, "updated_at": bson::DateTime::from_chrono(bot.updated_at) },
                doc! { "$set": { "status": "failed", "webhook_registered": false, "updated_at": bson::DateTime::now() } },
            ).await?;
        }
        return Err(error);
    }

    store_webhook_registration(
        db,
        adapter,
        doc! { "_id": bot_id, "is_active": true, "updated_at": bson::DateTime::from_chrono(bot.updated_at) },
    ).await
}

/// Finish a previously interrupted manual setup without overwriting an inbound activation.
pub(crate) async fn resume_manual_registration(
    db: &mongodb::Database,
    adapter: &dyn PlatformAdapter,
    bot: &ChannelBot,
) -> AppResult<()> {
    if bot.is_active && matches!(bot.status.as_str(), "pending" | "failed") {
        store_webhook_registration(
            db,
            adapter,
            doc! { "_id": &bot.id, "user_id": &bot.user_id, "is_active": true,
            "status": &bot.status, "updated_at": bson::DateTime::from_chrono(bot.updated_at) },
        )
        .await?;
    }
    Ok(())
}

async fn store_webhook_registration(
    db: &mongodb::Database,
    adapter: &dyn PlatformAdapter,
    filter: bson::Document,
) -> AppResult<()> {
    // Platforms with manual webhook setup (Discord, Lark, Feishu) return Ok
    // from register_webhook but the user must configure the URL themselves.
    // Only mark as fully registered for platforms where we actually set the URL.
    let auto_registered = adapter.registration().automatic_webhook;

    let (status, registered) = if auto_registered {
        ("active", true)
    } else {
        ("pending_webhook", false)
    };

    let now = bson::DateTime::from_chrono(Utc::now());
    db.collection::<ChannelBot>(COLLECTION_NAME)
        .update_one(
            filter,
            doc! { "$set": {
                "status": status,
                "webhook_registered": registered,
                "updated_at": now,
            }},
        )
        .await?;

    Ok(())
}

pub(crate) async fn mark_manager_channel_failed(
    db: &mongodb::Database,
    bot_id: &str,
) -> AppResult<()> {
    db.collection::<ChannelBot>(COLLECTION_NAME)
        .update_one(
            doc! { "_id": bot_id, "is_active": true, "credential_source": "telegram_manager" },
            doc! { "$set": {
                "status": "failed", "webhook_registered": false,
                "error": super::telegram_new_admin::MANAGER_WEBHOOK_ERROR,
                "updated_at": bson::DateTime::from_chrono(Utc::now()),
            }},
        )
        .await?;
    Ok(())
}

/// Mark a bot as failed (e.g. after webhook registration fails).
pub async fn mark_bot_failed(db: &mongodb::Database, bot_id: &str) -> AppResult<()> {
    let now = bson::DateTime::from_chrono(Utc::now());
    db.collection::<ChannelBot>(COLLECTION_NAME)
        .update_one(
            doc! { "_id": bot_id, "$or": [
                { "platform": { "$ne": "telegram" } },
                { "is_active": true, "status": "pending", "webhook_registered": false }
            ] },
            doc! { "$set": {
                "status": "failed",
                "updated_at": now,
            }},
        )
        .await?;
    Ok(())
}

/// List all active bots for a user, newest first.
pub async fn list_bots(db: &mongodb::Database, user_id: &str) -> AppResult<Vec<ChannelBot>> {
    let bots: Vec<ChannelBot> = db
        .collection::<ChannelBot>(COLLECTION_NAME)
        .find(doc! { "user_id": user_id, "is_active": true })
        .sort(doc! { "created_at": -1 })
        .await?
        .try_collect()
        .await?;
    Ok(bots)
}

/// The actor and every organization they administer: the owners whose
/// channel bots and routes the actor manages.
pub async fn managed_owner_ids(db: &mongodb::Database, actor: &str) -> AppResult<Vec<String>> {
    bot_owner_ids(db, actor, false).await
}

async fn bot_owner_ids(
    db: &mongodb::Database,
    actor: &str,
    members: bool,
) -> AppResult<Vec<String>> {
    use crate::models::user::{COLLECTION_NAME as USERS, User};

    let memberships = super::org_service::list_memberships_for_member(db, actor, false).await?;
    let org_ids: Vec<_> = memberships
        .into_iter()
        .filter(|membership| {
            if members {
                membership.role.can_proxy()
            } else {
                membership.role.can_admin()
            }
        })
        .map(|membership| membership.org_user_id)
        .collect();
    let mut owner_ids = vec![actor.to_string()];
    if !org_ids.is_empty() {
        // Match the single-org ACL: a membership must still point to an org.
        let orgs: Vec<User> = db
            .collection::<User>(USERS)
            .find(doc! { "_id": { "$in": org_ids }, "user_type": "org" })
            .await?
            .try_collect()
            .await?;
        owner_ids.extend(orgs.into_iter().map(|org| org.id));
    }
    Ok(owner_ids)
}

/// List active personal and administered-org bots in one newest-first list.
pub async fn list_all_bots(db: &mongodb::Database, actor: &str) -> AppResult<Vec<ChannelBot>> {
    let owner_ids = managed_owner_ids(db, actor).await?;
    Ok(db
        .collection::<ChannelBot>(COLLECTION_NAME)
        .find(doc! { "user_id": { "$in": owner_ids }, "is_active": true })
        .sort(doc! { "created_at": -1, "_id": 1 })
        .await?
        .try_collect()
        .await?)
}

/// Human settings inventory; internal tool inventory retains administered owners.
pub(crate) async fn list_accessible_bots(
    db: &mongodb::Database,
    actor: &str,
) -> AppResult<Vec<ChannelBot>> {
    let owners = bot_owner_ids(db, actor, true).await?;
    Ok(db
        .collection::<ChannelBot>(COLLECTION_NAME)
        .find(doc! {"user_id":{"$in":owners},"is_active":true})
        .sort(doc! {"created_at":-1,"_id":1})
        .await?
        .try_collect()
        .await?)
}

/// Get a bot by ID regardless of ownership.
pub async fn find_active_webhook_bot(
    db: &mongodb::Database,
    platform: &str,
    credential_source: &str,
    target: &str,
) -> AppResult<Option<ChannelBot>> {
    let deliverable = doc! {"status": {"$in": ["active", "pending_webhook"]}};
    let mut filter = doc! {
        "platform": platform, "credential_source": credential_source,
        "platform_bot_id": target, "is_active": true,
    };
    if super::channel_adapters::meta::is_meta(platform) {
        filter.insert("$or", bson::bson!([deliverable, {"meta_binding.operator_suspended": true}, {"meta_binding.subscription": "suspended"}]));
    } else {
        filter.extend(deliverable);
    }
    Ok(db.collection(COLLECTION_NAME).find_one(filter).await?)
}

/// Persist a subscription check. A missing subscription records its stable
/// code as the failure reason; a registered one clears webhook failures.
pub async fn record_subscription_state(
    db: &mongodb::Database,
    bot_id: &str,
    registered: bool,
    error: Option<&str>,
) -> AppResult<()> {
    let mut set = doc! {
        "diagnostics.subscription_state": { "registered": registered, "checked_at": mongodb::bson::DateTime::now(), "last_error": error },
    };
    if registered {
        set.insert("diagnostics.failure_reason", mongodb::bson::Bson::Null);
        set.insert("diagnostics.last_webhook_error", mongodb::bson::Bson::Null);
    } else {
        set.insert(
            "diagnostics.failure_reason",
            error.unwrap_or(super::channel_bot_health::codes::SUBSCRIPTION_MISSING),
        );
    }
    db.collection::<mongodb::bson::Document>(COLLECTION_NAME)
        .update_one(doc! { "_id": bot_id }, doc! { "$set": set })
        .await?;
    Ok(())
}

/// Record an unsuccessful post-write read-back without changing the durable
/// fact that the provider write succeeded.
pub async fn record_subscription_check_failure(
    db: &mongodb::Database,
    bot_id: &str,
) -> AppResult<()> {
    let code = super::channel_bot_health::codes::SUBSCRIPTION_CHECK_FAILED;
    db.collection::<mongodb::bson::Document>(COLLECTION_NAME)
        .update_one(
            doc! { "_id": bot_id },
            doc! { "$set": {
                "diagnostics.subscription_state": {
                    "registered": false,
                    "checked_at": mongodb::bson::DateTime::now(),
                    "last_error": code,
                },
                "diagnostics.failure_reason": code,
            } },
        )
        .await?;
    Ok(())
}

/// Best-effort record of one outbound send. Never fails the send path: the
/// platform outcome is already final when this runs.
pub async fn record_outbound_outcome(
    db: &mongodb::Database,
    bot_id: &str,
    error: Option<&crate::errors::AppError>,
) {
    record_outbound_outcome_with_reason(db, bot_id, error, None).await;
}

pub(crate) async fn record_outbound_outcome_with_reason(
    db: &mongodb::Database,
    bot_id: &str,
    error: Option<&crate::errors::AppError>,
    thread_failure: Option<super::channel_thread_service::gateway::ReplyFailure>,
) {
    let update = match error {
        Some(error) => {
            let mut failure = doc! {
                "code": error.error_code().to_string(),
                "reason": super::channel_bot_health::failure_code(error),
                "at": mongodb::bson::DateTime::now(),
            };
            if let Some(reason) = thread_failure.and_then(|class| class.reason()) {
                failure.insert("thread_reason", reason);
            }
            doc! { "$set": { "diagnostics.last_outbound_error": failure } }
        }
        None => doc! { "$set": {
            "diagnostics.last_outbound_at": mongodb::bson::DateTime::now(),
            "diagnostics.last_outbound_error": mongodb::bson::Bson::Null,
        } },
    };
    if let Err(error) = db
        .collection::<mongodb::bson::Document>(COLLECTION_NAME)
        .update_one(doc! { "_id": bot_id }, update)
        .await
    {
        tracing::warn!(%error, bot_id, "channel bot outbound diagnostics write failed");
    }
}

/// Records a delivery problem found after the bot was authenticated.
/// Unauthenticated rejections go to `channel_bot_health::record_webhook_rejection`.
pub async fn record_webhook_error(
    db: &mongodb::Database,
    bot_id: &str,
    reason: &str,
) -> AppResult<()> {
    db.collection::<mongodb::bson::Document>(COLLECTION_NAME).update_one(
        doc! { "_id": bot_id },
        doc! { "$set": {
            "diagnostics.last_webhook_error": { "code": reason, "reason": reason, "at": mongodb::bson::DateTime::now() },
            "diagnostics.failure_reason": reason
        } },
    ).await?;
    Ok(())
}

/// Best-effort liveness stamp after an authenticated, admitted inbound batch.
/// Clears webhook and failure diagnostics that the delivery disproves.
pub(crate) async fn record_inbound_success(
    db: &mongodb::Database,
    bot: &ChannelBot,
    source: super::channel_inbound_service::InboundSource,
) {
    let now = mongodb::bson::DateTime::now();
    let mut set = doc! {
        "diagnostics.last_inbound_at": now,
        "diagnostics.last_inbound_source": source.as_str(),
        "diagnostics.consecutive_errors": 0,
        "diagnostics.last_webhook_error": mongodb::bson::Bson::Null,
    };
    if source == super::channel_inbound_service::InboundSource::Webhook {
        set.insert("diagnostics.last_webhook_at", now);
    }
    // Only delivery-shaped reasons are disproved by a successful delivery.
    let filter = doc! { "_id": &bot.id };
    let clear_reason = doc! {
        "_id": &bot.id,
        "diagnostics.failure_reason": { "$in": [
            super::channel_bot_health::codes::UNREGISTERED,
            super::channel_bot_health::codes::SUBSCRIPTION_MISSING,
            super::channel_bot_health::codes::WEBHOOK_MISSING,
            super::channel_bot_health::codes::RATE_LIMITED,
            super::channel_bot_health::codes::PROVIDER_UNAVAILABLE,
            super::channel_bot_health::codes::PROVIDER_ERROR,
        ] },
    };
    let collection = db.collection::<mongodb::bson::Document>(COLLECTION_NAME);
    let result = async {
        collection.update_one(filter, doc! { "$set": set }).await?;
        collection
            .update_one(
                clear_reason,
                doc! { "$set": { "diagnostics.failure_reason": mongodb::bson::Bson::Null } },
            )
            .await
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(%error, bot_id = %bot.id, "channel bot inbound diagnostics write failed");
    }
}

/// Separate receipt from routing: a missing ChannelMessage is not missing inbound.
pub(crate) async fn record_inbound_route(
    db: &mongodb::Database,
    bot: &ChannelBot,
    result: &'static str,
) {
    if let Err(error) = db
        .collection::<mongodb::bson::Document>(COLLECTION_NAME)
        .update_one(
            doc! { "_id": &bot.id, "user_id": &bot.user_id },
            doc! { "$set": { "diagnostics.last_route_at": mongodb::bson::DateTime::now(),
            "diagnostics.last_route_result": result } },
        )
        .await
    {
        tracing::warn!(%error, bot_id = %bot.id, "channel bot route diagnostics write failed");
    }
}

/// Bots whose NyxBot link is delivered by the Agent Event Gateway.
pub async fn gateway_linked_ids(
    db: &mongodb::Database,
    bot_ids: &[String],
) -> AppResult<std::collections::HashSet<String>> {
    if bot_ids.is_empty() {
        return Ok(Default::default());
    }
    let rows: Vec<mongodb::bson::Document> = db
        .collection::<mongodb::bson::Document>(crate::models::nyxbot_channel::COLLECTION_NAME)
        .find(doc! { "channel_bot_id": { "$in": bot_ids.to_vec() }, "transport": "gateway", "status": "active" })
        .projection(doc! { "channel_bot_id": 1 })
        .await?
        .try_collect()
        .await?;
    Ok(rows
        .iter()
        .filter_map(|row| row.get_str("channel_bot_id").ok().map(str::to_string))
        .collect())
}

pub async fn gateway_linked(db: &mongodb::Database, bot_id: &str) -> AppResult<bool> {
    Ok(gateway_linked_ids(db, &[bot_id.to_string()])
        .await?
        .contains(bot_id))
}

/// Admin listing across owners, ordered by id for stable pagination.
pub async fn list_all_filtered(
    db: &mongodb::Database,
    platform: Option<&str>,
    status: Option<&str>,
    limit: i64,
    offset: i64,
) -> AppResult<Vec<ChannelBot>> {
    let mut filter = doc! {};
    if let Some(platform) = platform {
        filter.insert("platform", platform);
    }
    if let Some(status) = status {
        filter.insert("status", status);
    }
    Ok(db
        .collection(COLLECTION_NAME)
        .find(filter)
        .sort(doc! { "_id": 1 })
        .skip(offset as u64)
        .limit(limit)
        .await?
        .try_collect()
        .await?)
}

pub async fn get_bot(db: &mongodb::Database, bot_id: &str) -> AppResult<ChannelBot> {
    db.collection::<ChannelBot>(COLLECTION_NAME)
        .find_one(doc! { "_id": bot_id })
        .await?
        .ok_or_else(|| AppError::ChannelBotNotFound(bot_id.to_string()))
}

/// Get a bot by ID with ownership verification.
/// Set the bot preference after the caller has fenced the human owner's
/// management authority in this same transaction.
pub(crate) async fn set_guest_access_v1_in_session(
    db: &mongodb::Database,
    tx: &mut mongodb::ClientSession,
    bot_id: &str,
    owner_id: &str,
    expected_revision: i64,
    enabled: bool,
) -> AppResult<i64> {
    if expected_revision < 0 {
        return Err(AppError::ValidationError(
            "Bot guest access revision must be nonnegative".into(),
        ));
    }
    let conflict = || AppError::Conflict("Bot guest access changed. Reload its settings.".into());
    let revision = if expected_revision == 0 {
        bson::Bson::Document(doc! {"$in":[0_i64,bson::Bson::Null]})
    } else {
        expected_revision.into()
    };
    let filter = doc! {
        "_id":bot_id, "user_id":owner_id, "is_active":true,
        "guest_access_v1_revision":revision,
    };
    let bots = db.collection::<bson::Document>(COLLECTION_NAME);
    let current = bots
        .find_one(filter.clone())
        .projection(doc! {"guest_access_v1":1})
        .session(&mut *tx)
        .await?
        .ok_or_else(conflict)?;
    let saved = match current.get("guest_access_v1") {
        None => false,
        Some(bson::Bson::Boolean(saved)) => *saved,
        Some(_) => return Err(conflict()),
    };
    let mut set = doc! {"channel_guest_preference_fence":uuid::Uuid::new_v4().to_string()};
    let revision = if saved == enabled {
        expected_revision
    } else {
        let next = expected_revision.checked_add(1).ok_or_else(conflict)?;
        set.insert("guest_access_v1", enabled);
        set.insert("guest_access_v1_revision", next);
        next
    };
    // Touch the bot for both cases so any prepared configuration activated
    // by this transaction serializes with transfer, deletion and dispatch.
    let changed = bots
        .update_one(filter, doc! {"$set":set})
        .session(tx)
        .await?;
    if changed.matched_count != 1 {
        return Err(conflict());
    }
    Ok(revision)
}

pub async fn get_bot_for_user(
    db: &mongodb::Database,
    bot_id: &str,
    user_id: &str,
) -> AppResult<ChannelBot> {
    let bot = db
        .collection::<ChannelBot>(COLLECTION_NAME)
        .find_one(doc! { "_id": bot_id, "user_id": user_id })
        .await?
        .ok_or_else(|| AppError::ChannelBotNotFound(bot_id.to_string()))?;
    super::platform_bot_authority::require_personal_routes(db, bot_id).await?;
    Ok(bot)
}

/// Decrypt the encrypted bot token.
pub async fn decrypt_bot_token(
    encryption_keys: &EncryptionKeys,
    bot: &ChannelBot,
) -> AppResult<zeroize::Zeroizing<String>> {
    let bytes =
        super::channel_registration::open_secret(encryption_keys, bot, "bot_token_encrypted")
            .await?
            .ok_or_else(|| AppError::Internal("Missing channel bot token".into()))?;
    crate::crypto::guarded_utf8(bytes).map_err(|e| {
        AppError::Internal(format!("bot token decryption produced invalid UTF-8: {e}"))
    })
}

/// Soft-delete a bot: deregister webhook, deactivate bot and its conversations.
///
/// Webhook deregistration errors are logged but do not fail the operation,
/// because the bot token may have already been revoked on the platform side.
#[allow(clippy::too_many_arguments)]
pub fn delete_bot<'a>(
    db: &'a mongodb::Database,
    config: &'a AppConfig,
    http_client: &'a reqwest::Client,
    encryption_keys: &'a EncryptionKeys,
    adapter: &'a dyn PlatformAdapter,
    bot_id: &'a str,
    user_id: &'a str,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = AppResult<Option<&'static str>>> + Send + 'a>>
{
    // Bound the caller's future size across nested lifecycle/ingress work.
    // This preserves the normal executor stack and all existing effect fences.
    Box::pin(delete_bot_dispatch(
        db,
        config,
        http_client,
        encryption_keys,
        adapter,
        bot_id,
        user_id,
    ))
}

/// Normal HTTP deletion has the full application state available. Manual Meta
/// registrations can therefore reuse the provider erasure path after their
/// subscription is confirmed removed; managed OAuth grants stay retained for
/// signed provider cleanup.
pub async fn delete_bot_with_state(
    state: &crate::AppState,
    adapter: &dyn PlatformAdapter,
    bot_id: &str,
    user_id: &str,
) -> AppResult<Option<&'static str>> {
    delete_bot_with_state_as_actor(state, adapter, bot_id, user_id, user_id).await
}

pub async fn delete_bot_with_state_as_actor(
    state: &crate::AppState,
    adapter: &dyn PlatformAdapter,
    bot_id: &str,
    user_id: &str,
    actor: &str,
) -> AppResult<Option<&'static str>> {
    let bot = get_bot_for_user(&state.db, bot_id, user_id).await?;
    delete_bot_observed_with_state(state, adapter, &bot, actor).await
}

pub(crate) async fn delete_bot_observed_with_state(
    state: &crate::AppState,
    adapter: &dyn PlatformAdapter,
    bot: &ChannelBot,
    actor: &str,
) -> AppResult<Option<&'static str>> {
    let bot_id = bot.id.as_str();
    let user_id = bot.user_id.as_str();
    let manual_meta = super::channel_adapters::meta::is_meta(&bot.platform)
        && bot.credential_source != "platform";
    let result = if super::channel_adapters::meta::is_meta(&bot.platform) {
        delete_meta_bot(
            &state.db,
            &state.config,
            &state.http_client,
            &state.encryption_keys,
            bot,
            actor,
        )
        .await?
    } else {
        delete_bot(
            &state.db,
            &state.config,
            &state.http_client,
            &state.encryption_keys,
            adapter,
            bot_id,
            user_id,
        )
        .await?
    };
    if manual_meta && result == Some("removed") {
        let current = match get_bot_for_user(&state.db, bot_id, user_id).await {
            Ok(current) => current,
            Err(AppError::ChannelBotNotFound(_))
                if super::channel_meta_service::grants::completion_for(
                    &state.db,
                    bot_id,
                    &bot.meta_binding
                        .as_ref()
                        .ok_or_else(|| AppError::Conflict("Inbox grant is missing".into()))?
                        .grant_id,
                )
                .await? =>
            {
                return Ok(Some("removed"));
            }
            Err(error) => return Err(error),
        };
        #[cfg(test)]
        super::durable_wake_tests::after("meta_manual_before_purge_authority").await;
        if current.credential_source != bot.credential_source
            || current
                .meta_binding
                .as_ref()
                .map(|binding| &binding.grant_id)
                != bot.meta_binding.as_ref().map(|binding| &binding.grant_id)
            || !super::channel_meta_service::grants::manual_purge_authorized(&state.db, &current)
                .await?
        {
            return Err(AppError::Conflict(
                "Manual inbox deletion authority changed".into(),
            ));
        }
        let grant_id = current
            .meta_binding
            .as_ref()
            .map(|binding| binding.grant_id.as_str())
            .unwrap_or_default();
        if super::channel_meta_service::scope_erasure::required(&state.db, bot_id, grant_id).await?
        {
            // Delivery and the subscription are already stopped. Local pages
            // continue through the durable manual obligation and sweeper;
            // ordinary progress is a successful Delete, not a conflict.
            super::channel_meta_service::scope_erasure::manual_pass(state, &current).await?;
        } else {
            super::personal_erasure_service::erase_provider_inbox(state, bot_id, grant_id).await?;
        }
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn delete_meta_bot(
    db: &mongodb::Database,
    config: &AppConfig,
    http_client: &reqwest::Client,
    encryption_keys: &EncryptionKeys,
    bot: &ChannelBot,
    actor: &str,
) -> AppResult<Option<&'static str>> {
    super::channel_meta_service::MetaService {
        db,
        config,
        http: http_client,
        keys: encryption_keys,
        endpoints: Default::default(),
    }
    .delete_snapshot(actor, bot)
    .await
}

async fn delete_bot_dispatch(
    db: &mongodb::Database,
    config: &AppConfig,
    http_client: &reqwest::Client,
    encryption_keys: &EncryptionKeys,
    adapter: &dyn PlatformAdapter,
    bot_id: &str,
    user_id: &str,
) -> AppResult<Option<&'static str>> {
    let bot = get_bot_for_user(db, bot_id, user_id).await?;
    if super::channel_adapters::meta::is_meta(&bot.platform) {
        return delete_meta_bot(db, config, http_client, encryption_keys, &bot, user_id).await;
    }
    if bot.platform == "telegram" {
        return super::telegram_new_service::with_operation(
            db,
            &format!("telegram-manager-identity:{}", bot.platform_bot_id),
            delete_bot_inner(db, http_client, encryption_keys, adapter, bot_id, user_id),
        )
        .await;
    }
    if bot.platform == "telegram-new" {
        return super::telegram_new_service::with_operation(db, &format!("telegram-child:{}", bot.platform_bot_id), async {
            db.collection::<bson::Document>(crate::models::telegram_bot_request::MANAGED_BOTS).update_many(doc! {"telegram_bot_id": bot.platform_bot_id.parse::<i64>().unwrap_or_default()}, doc! {"$set": {"retired": true}}).await?;
            delete_bot_inner(db, http_client, encryption_keys, adapter, bot_id, user_id).await?;
            db.collection::<bson::Document>(crate::models::telegram_bot_request::COLLECTION_NAME).update_one(doc! {"_id": bot_id}, doc! {"$set": {"status": "cancelled", "active": false}, "$inc": {"revision": 1}}).await?;
            let service = super::telegram_new_service::TelegramNewService {
                manager_id: None, db, config, keys: encryption_keys, api: super::telegram_new_api::TelegramApi::new(http_client),
            };
            Ok(Some(service.remove_owned_webhook(&bot).await.unwrap_or("failed")))
        }).await;
    }
    delete_bot_serialized(db, http_client, encryption_keys, adapter, bot_id, user_id).await
}

async fn delete_bot_serialized(
    db: &mongodb::Database,
    http_client: &reqwest::Client,
    encryption_keys: &EncryptionKeys,
    adapter: &dyn PlatformAdapter,
    bot_id: &str,
    user_id: &str,
) -> AppResult<Option<&'static str>> {
    super::channel_retry_ingress::with_lifecycle(
        db,
        adapter.serializes_lifecycle(),
        bot_id,
        async {
            let work = delete_bot_inner(db, http_client, encryption_keys, adapter, bot_id, user_id);
            if adapter.serializes_lifecycle() {
                super::channel_retry_ingress::with_ingress(db, bot_id, work).await
            } else {
                work.await
            }
        },
    )
    .await
}

fn deactivation(now: bson::DateTime, connection_webhook: bool) -> bson::Document {
    doc! {"$set":{"is_active":false,"status":"inactive","webhook_registered":connection_webhook,"updated_at":now}}
}

fn owned_conversations(bot_id: &str, user_id: &str) -> bson::Document {
    doc! {"channel_bot_id": bot_id, "$or":[{"user_id":user_id},{"user_id":null}]}
}

async fn delete_bot_inner(
    db: &mongodb::Database,
    http_client: &reqwest::Client,
    encryption_keys: &EncryptionKeys,
    adapter: &dyn PlatformAdapter,
    bot_id: &str,
    user_id: &str,
) -> AppResult<Option<&'static str>> {
    let bot = get_bot_for_user(db, bot_id, user_id).await?;

    // Best-effort webhook deregistration
    if bot.platform != "telegram-new"
        && bot.credential_source != "connection"
        && bot.credential_source != "telegram_manager"
        && bot.webhook_registered
        && !adapter.serializes_lifecycle()
        && (bot.platform != "telegram" || bot.is_active)
        && (bot.platform != "telegram"
            || !is_telegram_manager_identity(db, &bot.platform_bot_id).await?)
        && let Ok(token) = decrypt_bot_token(encryption_keys, &bot).await
        && (bot.platform != "telegram"
            || verify_telegram_token_identity(http_client, adapter, &bot, &token)
                .await
                .is_ok())
    {
        let _ = adapter
            .remove_bot_webhook(db, http_client, &bot, &token)
            .await;
    }

    let now = bson::DateTime::from_chrono(Utc::now());

    let connection_webhook = bot.credential_source == "connection"
        && super::channel_connection_webhook_service::supports(adapter);

    // Keep possible remote subscriptions eligible for cleanup after deletion.
    // A handover or edit during webhook cleanup must not deactivate the new owner’s bot.
    let deleted = db.collection::<ChannelBot>(COLLECTION_NAME)
        .update_one(
            doc! { "_id": bot_id, "user_id": user_id, "updated_at": bson::DateTime::from_chrono(bot.updated_at) },
            deactivation(now, connection_webhook),
        )
        .await?;
    if deleted.matched_count != 1 {
        return Err(AppError::Conflict(
            "Channel bot changed during deletion; retry with its current state".into(),
        ));
    }

    super::org_channel_service::defaults::erase(db, doc! {"channel_bot_id":bot_id}).await?;
    purge_guest_data(db, bot_id).await?;

    // Deactivate all conversations tied to this bot
    db.collection::<mongodb::bson::Document>(CONVERSATIONS)
        .update_many(
            owned_conversations(bot_id, user_id),
            doc! { "$set": {
                "is_active": false,
                "updated_at": now,
            }},
        )
        .await?;

    if adapter.serializes_lifecycle() {
        for collection in [
            crate::models::channel_email::SENDS,
            crate::models::channel_email::RECEIPTS,
            crate::models::channel_email::BATCHES,
        ] {
            db.collection::<bson::Document>(collection)
                .delete_many(doc! { "bot_id": bot_id, "user_id": user_id })
                .await?;
        }
    }
    let cleanup = if connection_webhook {
        let result = super::channel_connection_webhook_service::remove(
            db,
            encryption_keys,
            http_client,
            adapter,
            &bot,
        )
        .await;
        if result.is_ok() {
            db.collection::<ChannelBot>(COLLECTION_NAME)
                .update_one(
                    doc! { "_id": bot_id, "is_active": false },
                    doc! { "$set": { "webhook_registered": false } },
                )
                .await?;
        }
        Some(if result.is_ok() { "removed" } else { "failed" })
    } else if adapter.serializes_lifecycle() {
        let result = async {
            let token = decrypt_bot_token(encryption_keys, &bot).await?;
            adapter
                .remove_bot_webhook(db, http_client, &bot, &token)
                .await
        }
        .await;
        Some(if result.is_ok() { "removed" } else { "failed" })
    } else if bot.credential_source == "platform" && bot.platform != "telegram-new" {
        Some(
            cleanup_managed_webhook(db, http_client, encryption_keys, adapter, &bot)
                .await
                .unwrap_or("failed"),
        )
    } else {
        None
    };
    Ok(cleanup)
}

async fn cleanup_managed_webhook(
    db: &mongodb::Database,
    http: &reqwest::Client,
    keys: &EncryptionKeys,
    adapter: &dyn PlatformAdapter,
    bot: &ChannelBot,
) -> AppResult<&'static str> {
    let Some((field, value)) = adapter.managed_webhook_scope(bot) else {
        return Ok("not_applicable");
    };
    let mut filter = doc! { "_id": { "$ne": &bot.id }, "platform": &bot.platform, "credential_source": "platform", "is_active": true };
    filter.insert(field, value);
    if db
        .collection::<ChannelBot>(COLLECTION_NAME)
        .find_one(filter)
        .await?
        .is_some()
    {
        return Ok("retained_shared");
    }
    let descriptor = adapter
        .platform_credentials()
        .ok_or_else(super::channel_managed::unavailable)?;
    let platform =
        super::platform_credential_service::load_decrypted(db, keys, &descriptor).await?;
    let token = decrypt_bot_token(keys, bot).await?;
    let credentials = BotCredentials {
        billing: None,
        token: &token,
        platform_bot_id: Some(&bot.platform_bot_id),
        platform_secrets: Some(&platform),
    };
    adapter
        .remove_managed_webhook_override(http, &credentials, bot)
        .await?;
    Ok("removed")
}

/// Verify/repair under the same fence as credential rotation and deletion.
pub fn verify_serialized_bot<'a>(
    db: &'a mongodb::Database,
    keys: &'a EncryptionKeys,
    http: &'a reqwest::Client,
    adapter: &'a dyn PlatformAdapter,
    bot_id: &'a str,
    owner_id: &'a str,
    url: &'a str,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = AppResult<ChannelBot>> + Send + 'a>> {
    // Bound the caller's future size across nested lifecycle/ingress work.
    // This preserves the normal executor stack and all existing effect fences.
    Box::pin(verify_under_lifecycle(
        db, keys, http, adapter, bot_id, owner_id, url,
    ))
}

async fn verify_under_lifecycle(
    db: &mongodb::Database,
    keys: &EncryptionKeys,
    http: &reqwest::Client,
    adapter: &dyn PlatformAdapter,
    bot_id: &str,
    owner_id: &str,
    url: &str,
) -> AppResult<ChannelBot> {
    super::channel_retry_ingress::with_lifecycle(db, true, bot_id, async {
        let bot = get_bot_for_user(db, bot_id, owner_id).await?;
        if !bot.is_active {
            return Err(AppError::ChannelBotInactive("Bot has been deleted".into()));
        }
        let token = decrypt_bot_token(keys, &bot).await?;
        adapter
            .verify_bot_token(
                http,
                &BotCredentials {
                    billing: None,
                    token: &token,
                    platform_bot_id: Some(&bot.platform_bot_id),
                    platform_secrets: None,
                },
            )
            .await?;
        adapter.validate_stored_verification(&bot)?;
        register_webhook_inner(db, http, adapter, bot_id, &token, url, "").await?;
        get_bot_for_user(db, bot_id, owner_id).await
    })
    .await
}

/// Acquire all Aurinko effect fences before changing owner or bot state.
/// A busy request leaves the owner able to authenticate and retry deletion.
/// Hard deletion removes credentials locally; upstream subscriptions become inert.
pub async fn delete_owner_aurinko_channels(db: &mongodb::Database, owner: &str) -> AppResult<()> {
    use super::coordination_service::EventDedupStore;
    let claims = claim_owner_aurinko_lifecycle(db, owner).await?;
    let result = async {
        db.collection::<ChannelBot>(COLLECTION_NAME)
            .delete_many(doc! { "user_id": owner, "platform": "aurinko" })
            .await?;
        for collection in [
            CONVERSATIONS,
            crate::models::channel_message::COLLECTION_NAME,
        ] {
            db.collection::<bson::Document>(collection)
                .delete_many(doc! { "user_id": owner, "platform": "aurinko" })
                .await?;
        }
        Ok(())
    }
    .await;
    for claim in claims {
        EventDedupStore::release(db, &claim).await?;
    }
    result
}

/// Non-destructive admission claims held across personal-erasure acceptance.
/// Failure releases every acquired claim; no bot, subscription or user changes.
pub(crate) async fn claim_owner_aurinko_lifecycle(
    db: &mongodb::Database,
    owner: &str,
) -> AppResult<Vec<super::coordination_service::EventDedupClaim>> {
    use super::coordination_service::{EventDedupClaimResult, EventDedupStore};
    let bots: Vec<ChannelBot> = db
        .collection::<ChannelBot>(COLLECTION_NAME)
        .find(doc! {"user_id":owner,"platform":"aurinko"})
        .sort(doc! {"_id":1})
        .limit(65)
        .await?
        .try_collect()
        .await?;
    if bots.len() > 64 {
        return Err(AppError::Conflict(
            "Remove excess email connections in batches before account deletion".into(),
        ));
    }
    let mut claims = Vec::new();
    let result: AppResult<()> = async {
        for bot in &bots {
            for namespace in ["channel-bot-lifecycle", "channel-bot-ingress"] {
                match EventDedupStore::claim(
                    db,
                    namespace,
                    &bot.id,
                    "mutation",
                    std::time::Duration::from_secs(120),
                )
                .await?
                {
                    EventDedupClaimResult::Claimed(claim) => claims.push(claim),
                    EventDedupClaimResult::Duplicate => {
                        return Err(super::channel_retry_ingress::retry_later());
                    }
                }
            }
        }
        Ok(())
    }
    .await;
    if let Err(error) = result {
        for claim in claims {
            let _ = EventDedupStore::release(db, &claim).await;
        }
        return Err(error);
    }
    Ok(claims)
}

pub(crate) async fn purge_guest_data(db: &mongodb::Database, bot_id: &str) -> AppResult<()> {
    let bots = db.collection::<bson::Document>(COLLECTION_NAME);
    let retiring = doc! {"_id":bot_id,"is_active":false,"channel_guest_data_present":true};
    let Some(bot) = bots
        .find_one(retiring.clone())
        .projection(doc! {"platform":1})
        .await?
    else {
        return Ok(());
    };
    // Meta's provider-approved cleanup retains other grants on the same inbox.
    if !bot
        .get_str("platform")
        .is_ok_and(super::channel_adapters::meta::is_meta)
    {
        super::channel_guest_access::personal_records::purge_bot(db, bot_id).await?;
    }
    super::channel_guest_access::setup::purge_bot(db, bot_id).await?;
    super::channel_guest_access::purge_bot(db, bot_id).await?;
    bots.update_one(
        retiring,
        doc! {"$set":{"channel_guest_retirement_complete":true}},
    )
    .await?;
    Ok(())
}

/// Retire the departing owner's dataset in bounded pages. The cutoff was
/// committed with transfer so a crash leaves the next pass resumable.
pub(crate) async fn sweep_guest_retirement(db: &mongodb::Database) -> AppResult<()> {
    let db = super::transaction_service::durable_database(db);
    let bots = db.collection::<bson::Document>(COLLECTION_NAME);
    let mut rows = bots
        .find(doc! {"channel_guest_purge_before_ownership":{"$gt":0_i64}})
        .projection(doc! {"channel_guest_purge_before_ownership":1,"platform":1})
        .sort(doc! {"channel_guest_purge_before_ownership":1,"_id":1})
        .limit(32)
        .await?;
    while let Some(row) = rows.try_next().await? {
        let bot_id = row
            .get_str("_id")
            .map_err(|_| AppError::Internal("Invalid retiring channel bot".into()))?;
        let cutoff = row
            .get_i64("channel_guest_purge_before_ownership")
            .map_err(|_| AppError::Internal("Invalid channel cleanup cutoff".into()))?;
        if !super::channel_guest_access::personal_records::purge_before_ownership(
            &db, bot_id, cutoff,
        )
        .await?
        {
            continue;
        }
        super::channel_guest_access::purge_observations_before_ownership(&db, bot_id, cutoff)
            .await?;
        bots.update_one(
            doc! {"_id":bot_id,"channel_guest_purge_before_ownership":cutoff},
            doc! {"$unset":{"channel_guest_purge_before_ownership":""}},
        )
        .await?;
    }
    let mut rows = bots
        .find(doc! {
            "is_active":false,"channel_guest_data_present":true,
            "channel_guest_retirement_complete":{"$ne":true},
            "platform":{"$nin":["messenger","instagram"]},
        })
        .projection(doc! {"_id":1})
        .limit(32)
        .await?;
    while let Some(row) = rows.try_next().await? {
        let id = row
            .get_str("_id")
            .map_err(|_| AppError::Internal("Invalid retiring channel bot".into()))?;
        purge_guest_data(&db, id).await?;
    }
    Ok(())
}

/// Erasure uses confirmed cleanup, unlike the ordinary best-effort delete UX.
/// The inactive bot retains its encrypted retry capability until this durable
/// marker is written. A crash after the remote effect repeats an idempotent
/// removal using the same bot/connection and never claims a wider grant.
pub(crate) async fn erase_personal_bot(
    state: &crate::AppState,
    adapter: &dyn PlatformAdapter,
    owner: &str,
    bot_id: &str,
) -> AppResult<()> {
    let durable = super::transaction_service::durable_database(&state.db);
    let db = &durable;
    let config = &state.config;
    let http = &state.http_client;
    let keys = &state.encryption_keys;
    if super::channel_adapters::meta::is_meta(adapter.platform_id()) {
        let accepted = db
            .collection::<bson::Document>(crate::models::user::COLLECTION_NAME)
            .find_one(doc! {"_id":owner,"is_active":false,"platform_personal_deleting":true})
            .await?;
        if accepted.is_none() {
            return Err(AppError::Forbidden("Personal erasure is not active".into()));
        }
        let bot = get_bot_for_user(db, bot_id, owner).await?;
        db.collection::<bson::Document>(COLLECTION_NAME)
            .update_one(
                doc! {"_id":bot_id,"user_id":owner},
                doc! {"$set":{"meta_account_retiring":true}},
            )
            .await?;
        let manual_purge =
            super::channel_meta_service::grants::manual_purge_authorized(db, &bot).await?;
        super::channel_meta_service::MetaService {
            db,
            config,
            http,
            keys,
            endpoints: Default::default(),
        }
        .disconnect(&bot)
        .await?;
        #[cfg(test)]
        super::durable_wake_tests::after("meta_account_after_disconnect").await;
        let stopped = match get_bot_for_user(db, bot_id, owner).await {
            Ok(stopped) => stopped,
            Err(AppError::ChannelBotNotFound(_))
                if super::channel_meta_service::grants::completion_for(
                    db,
                    bot_id,
                    &bot.meta_binding
                        .as_ref()
                        .ok_or_else(|| AppError::Conflict("Inbox grant is missing".into()))?
                        .grant_id,
                )
                .await? =>
            {
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let same_grant_generation = stopped
            .meta_binding
            .as_ref()
            .zip(bot.meta_binding.as_ref())
            .is_some_and(|(live, captured)| {
                live.grant_id == captured.grant_id && live.generation == captured.generation
            });
        if (manual_purge && same_grant_generation)
            || super::channel_meta_service::grants::manual_purge_authorized(db, &stopped).await?
        {
            let grant = &stopped
                .meta_binding
                .as_ref()
                .ok_or_else(|| AppError::Conflict("Inbox grant is missing".into()))?
                .grant_id;
            if super::channel_meta_service::scope_erasure::required(db, bot_id, grant).await? {
                // Progress keeps the ordinary channel domain pending while
                // the exact manual obligation drains its bounded pages.
                super::channel_meta_service::scope_erasure::manual_pass(state, &stopped).await?;
            } else {
                super::personal_erasure_service::erase_provider_inbox(state, bot_id, grant).await?;
            }
            return Ok(());
        }
        // Personal erasure retires only the departing owner's authority. A
        // signed provider request independently authorizes any wider purge.
        super::channel_meta_journal_erasure::attribute_legacy(
            db,
            &bot,
            &state.token_exchange_cache,
        )
        .await?;
        super::channel_meta_service::provider::retire_account_inbox(db, owner, bot_id).await?;
        return Ok(());
    }
    super::channel_retry_ingress::with_lifecycle(db, true, bot_id, async {
        super::channel_retry_ingress::with_ingress(db, bot_id, async {
            let mut tx=db.client().start_session().await?;
            tx.start_transaction().read_concern(mongodb::options::ReadConcern::snapshot())
                .write_concern(mongodb::options::WriteConcern::majority()).await?;
            let result:AppResult<()> = async {
                let owner_fence=db.collection::<bson::Document>(crate::models::user::COLLECTION_NAME).update_one(
                    doc! {"_id":owner,"is_active":false,"platform_personal_deleting":true},
                    doc! {"$inc":{"channel_erasure_fence":1_i64}}).session(&mut tx).await?;
                if owner_fence.matched_count!=1 {return Err(AppError::Conflict("Personal erasure authority changed".into()));}
                let changed=db.collection::<bson::Document>(COLLECTION_NAME).update_one(
                    doc! {"_id":bot_id,"user_id":owner},vec![doc! {"$set":{"is_active":false,"status":"inactive","updated_at":"$$NOW"}}])
                    .session(&mut tx).await?;
                if changed.matched_count!=1 {return Err(AppError::Conflict("Channel owner changed".into()));}
                Ok(())
            }.await;
            super::org_membership_authority::finish(tx,result).await?;
            purge_guest_data(db, bot_id).await?;
            let bot=get_bot_for_user(db,bot_id,owner).await?;
            let source=db.collection::<bson::Document>(COLLECTION_NAME).find_one(doc! {"_id":bot_id,"user_id":owner}).await?
                .ok_or_else(||AppError::Conflict("Channel owner changed".into()))?;
            if source.get_bool("personal_erasure_cleanup_complete").unwrap_or(false) {return Ok(());}
            let removal=async {
                if matches!(adapter.ingestion(), super::channel_platform::Ingestion::Poll{..}) {
                    return Ok("poll_admission_closed");
                }
                if bot.credential_source=="connection" {
                    if !super::channel_connection_webhook_service::supports(adapter) {
                        return if bot.webhook_registered {Err(AppError::Conflict("Connection webhook cleanup requires supported provider reconciliation".into()))} else {Ok("no_connection_webhook")};
                    }
                    super::channel_connection_webhook_service::remove(db,keys,http,adapter,&bot).await?;
                    return Ok("connection_webhook_removed");
                }
                if bot.platform=="telegram-new" {
                    return super::telegram_new_service::TelegramNewService {db,config,keys,manager_id:None,
                        api:super::telegram_new_api::TelegramApi::new(http)}.remove_owned_webhook(&bot).await;
                }
                if bot.platform=="telegram" && (bot.credential_source=="telegram_manager"
                    || is_telegram_manager_identity(db,&bot.platform_bot_id).await?) {
                    // The manager webhook is shared, never a person's resource.
                    return Ok("shared_manager_webhook_retained");
                }
                if bot.credential_source=="platform" {
                    return cleanup_managed_webhook(db,http,keys,adapter,&bot).await;
                }
                let token=decrypt_bot_token(keys,&bot).await?;
                if bot.platform=="telegram" {verify_telegram_token_identity(http,adapter,&bot,&token).await?;}
                adapter.remove_bot_webhook(db,http,&bot,&token).await?;
                Ok("personal_webhook_removed")
            };
            let basis=tokio::time::timeout(std::time::Duration::from_secs(30),removal).await
                .map_err(|_|AppError::Conflict("Channel webhook cleanup is unconfirmed; retained capability will retry".into()))??;
            let changed=db.collection::<bson::Document>(COLLECTION_NAME).update_one(
                doc! {"_id":bot_id,"user_id":owner,"$expr":{"$eq":["$$ROOT",{"$literal":source}]}},
                vec![doc! {"$set":{"personal_erasure_cleanup_complete":true,"personal_erasure_cleanup_basis":{"$literal":basis},
                    "personal_erasure_cleanup_at":"$$NOW","webhook_registered":false}}]).await?;
            if changed.matched_count!=1 {return Err(AppError::Conflict("Channel changed during cleanup; retry current capability".into()));}
            Ok(())
        }).await
    }).await
}

/// Serialize a human owner's management action with account disable, erasure,
/// organization departure and administrator demotion. Cleanup workers that
/// retire lost authority deliberately do not use this actor-facing fence.
pub(crate) async fn fence_owner_management(
    db: &mongodb::Database,
    tx: &mut mongodb::ClientSession,
    actor: &str,
    owner: &str,
) -> AppResult<()> {
    super::org_membership_authority::fence_live_member(db, actor, tx).await?;
    if actor == owner {
        if db
            .collection::<bson::Document>(crate::models::user::COLLECTION_NAME)
            .find_one(doc! {
                "_id": owner,
                "is_active": true,
                "platform_personal_deleting": {"$ne": true},
            })
            .session(&mut *tx)
            .await?
            .is_none()
        {
            return Err(AppError::Forbidden("Inbox owner is unavailable".into()));
        }
    } else {
        super::org_membership_authority::fence_org(db, owner, tx).await?;
        if db
            .collection::<bson::Document>(crate::models::user::COLLECTION_NAME)
            .find_one(doc! {
                "_id": owner,
                "user_type": "org",
                "is_active": true,
                "platform_personal_deleting": {"$ne": true},
            })
            .session(&mut *tx)
            .await?
            .is_none()
        {
            return Err(AppError::Forbidden(
                "Inbox organization is unavailable".into(),
            ));
        }
        if db
            .collection::<bson::Document>("org_memberships")
            .find_one(doc! {
                "org_user_id": owner,
                "member_user_id": actor,
                "role": "admin",
                "revoked_at": null,
            })
            .session(&mut *tx)
            .await?
            .is_none()
        {
            return Err(AppError::Forbidden(
                "Organization administrator access changed during inbox setup".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    mod guest_preferences;
    mod historical;
    mod mixed_records;
    use super::*;
    use std::sync::{Arc, Mutex};

    use crate::crypto::local_key_provider::LocalKeyProvider;
    use crate::services::channel_platform::{InboundMessage, OutboundReply};

    #[test]
    fn webhook_secret_hash_matches_sha256() {
        let raw = "test_secret_value";
        let hash = hex::encode(Sha256::digest(raw.as_bytes()));
        // Verify we get a 64-char hex string (256 bits)
        assert_eq!(hash.len(), 64);
        // Verify deterministic
        let hash2 = hex::encode(Sha256::digest(raw.as_bytes()));
        assert_eq!(hash, hash2);
    }

    #[test]
    fn webhook_secret_different_inputs_different_hashes() {
        let hash_a = hex::encode(Sha256::digest(b"secret_a"));
        let hash_b = hex::encode(Sha256::digest(b"secret_b"));
        assert_ne!(hash_a, hash_b);
    }

    use crate::services::channel_adapters::lark::parse_lark_bot_credentials;

    struct RecordingAdapter {
        seen_tokens: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl PlatformAdapter for RecordingAdapter {
        fn media_capabilities(&self) -> crate::services::channel_platform::MediaCapabilities {
            crate::services::channel_platform::MediaCapabilities::NONE
        }
        fn outbound_capabilities(&self) -> crate::services::channel_platform::OutboundCapabilities {
            crate::services::channel_platform::OutboundCapabilities::NONE
        }
        fn registration(&self) -> RegistrationDescriptor {
            crate::services::channel_adapters::lark::lark_registration()
        }
        fn updated_token(
            &self,
            current: &str,
            fields: &RegistrationValues<'_>,
        ) -> AppResult<Option<zeroize::Zeroizing<String>>> {
            crate::services::channel_adapters::lark::updated_lark_token(current, fields)
        }
        fn platform_id(&self) -> &str {
            "lark"
        }

        async fn verify_webhook(
            &self,
            _bot: &ChannelBot,
            _secrets: Option<&crate::services::channel_platform::PlatformVerifySecrets>,
            _headers: &axum::http::HeaderMap,
            _body: &[u8],
        ) -> AppResult<()> {
            unimplemented!("verify_webhook is not used in these tests")
        }

        async fn parse_inbound(&self, _body: &[u8]) -> AppResult<Vec<InboundMessage>> {
            unimplemented!("parse_inbound is not used in these tests")
        }

        async fn send_reply(
            &self,
            _http: &reqwest::Client,
            credentials: &crate::services::channel_platform::BotCredentials<'_>,
            _conversation_id: &str,
            _reply: &OutboundReply,
        ) -> AppResult<Option<String>> {
            let _bot_token = credentials.token;
            unimplemented!("send_reply is not used in these tests")
        }

        async fn register_webhook(
            &self,
            _http: &reqwest::Client,
            _bot_token: &str,
            _webhook_url: &str,
            _secret: &str,
        ) -> AppResult<()> {
            unimplemented!("register_webhook is not used in these tests")
        }

        async fn verify_bot_token(
            &self,
            _http: &reqwest::Client,
            credentials: &crate::services::channel_platform::BotCredentials<'_>,
        ) -> AppResult<BotIdentity> {
            let bot_token = credentials.token;
            self.seen_tokens.lock().unwrap().push(bot_token.to_string());
            Ok(BotIdentity {
                platform_bot_id: "cli_test".to_string(),
                display_name: None,
                platform_bot_username: "testbot".to_string(),
            })
        }
    }

    fn test_encryption_keys() -> EncryptionKeys {
        EncryptionKeys::with_provider(Arc::new(LocalKeyProvider::new([0x11; 32], None)))
    }

    async fn make_lark_bot(encryption_keys: &EncryptionKeys, bot_token: &str) -> ChannelBot {
        let mut bot = ChannelBot {
            meta_binding: None,
            manager_instance: None,
            diagnostics: Default::default(),
            x_events: None,
            last_verification: None,
            ownership_version: 0,
            guest_access_v1: false,
            guest_access_v1_revision: 0,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            platform: "lark".to_string(),
            label: "Test Bot".to_string(),
            credential_source: "user".to_string(),
            connection_id: None,
            poll_cursor: None,
            poll_lease_until: None,
            last_polled_at: None,
            poll_backoff_until: None,
            poll_error_count: 0,
            last_poll_notice: None,
            error: None,
            credential_continuity: None,
            secret_context_versions: Default::default(),
            registration_pin_encrypted: None,
            webhook_secret_encrypted: None,
            managed_setup: None,
            bot_token_encrypted: Vec::new(),
            platform_bot_id: "cli_test".to_string(),
            platform_bot_username: "testbot".to_string(),
            webhook_registered: false,
            webhook_secret_hash: "unused".to_string(),
            app_id: Some("old_app".to_string()),
            app_secret_encrypted: None,
            lark_verification_token_encrypted: None,
            lark_encrypt_key_encrypted: None,
            forward_url_encrypted: None,
            forward_origin: None,
            public_key: None,
            status: "pending_webhook".to_string(),
            is_active: true,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        bot.bot_token_encrypted = crate::services::channel_bot_record::encrypt(
            encryption_keys,
            &bot.id,
            &bot.user_id,
            "bot_token_encrypted",
            bot_token,
        )
        .await
        .unwrap();
        crate::services::channel_bot_record::mark_new(&mut bot, encryption_keys).unwrap();
        bot
    }

    #[tokio::test]
    async fn legacy_lifecycle_preserves_inactive_patch_and_manual_registration() {
        let db = crate::test_utils::connect_test_database("legacy_channel_lifecycle")
            .await
            .expect("real Mongo required");
        let keys = test_encryption_keys();
        let http = reqwest::Client::new();
        let mut bot = make_lark_bot(&keys, "app:secret").await;
        bot.is_active = false;
        db.collection::<ChannelBot>(COLLECTION_NAME)
            .insert_one(&bot)
            .await
            .unwrap();
        let adapter = crate::services::channel_adapters::lark::LarkFamilyAdapter::lark(Arc::new(
            crate::services::provider_token_exchange_service::TokenExchangeCache::new(),
        ));
        let patched = update_bot(
            &db,
            &keys,
            &http,
            &adapter,
            &bot.id,
            &bot.user_id,
            UpdateBotParams {
                x_events: None,
                label: Some("Renamed"),
                bot_token: None,
                app_id: None,
                app_secret: None,
                verification_token: None,
                encrypt_key: SecretPatch::Unchanged,
            },
        )
        .await
        .unwrap();
        assert_eq!(patched.label, "Renamed");
        assert!(!patched.is_active);
        register_webhook(
            &db,
            &http,
            &adapter,
            &bot.id,
            "app:secret",
            "https://nyxid.test/hook",
            "unused",
            &crate::test_utils::test_app_config(),
        )
        .await
        .unwrap();
        let registered = get_bot(&db, &bot.id).await.unwrap();
        assert_eq!(registered.status, "pending_webhook");
        assert!(!registered.webhook_registered);
        assert!(!registered.is_active);
        assert_eq!(registered.label, "Renamed");
        assert_eq!(
            db.collection::<bson::Document>("coordination_event_dedup")
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn rebuilds_composite_bot_token_when_only_app_id_changes() {
        let encryption_keys = test_encryption_keys();
        let http_client = reqwest::Client::new();
        let seen_tokens = Arc::new(Mutex::new(Vec::new()));
        let adapter = RecordingAdapter {
            seen_tokens: seen_tokens.clone(),
        };
        let bot = make_lark_bot(&encryption_keys, "old_app:old_secret").await;
        let params = UpdateBotParams {
            x_events: None,
            bot_token: None,
            label: None,
            verification_token: None,
            encrypt_key: SecretPatch::Unchanged,
            app_id: Some("new_app"),
            app_secret: None,
        };

        let rebuilt =
            maybe_rebuild_bot_token(&encryption_keys, &http_client, &adapter, &bot, &params)
                .await
                .unwrap()
                .unwrap();

        assert_eq!(
            seen_tokens.lock().unwrap().as_slice(),
            &["new_app:old_secret".to_string()]
        );
        let decrypted = crate::crypto::record_field::decrypt(
            &encryption_keys,
            COLLECTION_NAME,
            &bot.id,
            &bot.user_id,
            "bot_token_encrypted",
            Some(3),
            &rebuilt,
        )
        .await
        .unwrap();
        assert_eq!(
            std::str::from_utf8(&decrypted).unwrap(),
            "new_app:old_secret"
        );
    }

    #[tokio::test]
    async fn rebuilds_composite_bot_token_when_only_app_secret_changes() {
        let encryption_keys = test_encryption_keys();
        let http_client = reqwest::Client::new();
        let seen_tokens = Arc::new(Mutex::new(Vec::new()));
        let adapter = RecordingAdapter {
            seen_tokens: seen_tokens.clone(),
        };
        let bot = make_lark_bot(&encryption_keys, "old_app:old_secret").await;
        let params = UpdateBotParams {
            x_events: None,
            bot_token: None,
            label: None,
            verification_token: None,
            encrypt_key: SecretPatch::Unchanged,
            app_id: None,
            app_secret: Some("new_secret"),
        };

        let rebuilt =
            maybe_rebuild_bot_token(&encryption_keys, &http_client, &adapter, &bot, &params)
                .await
                .unwrap()
                .unwrap();

        assert_eq!(
            seen_tokens.lock().unwrap().as_slice(),
            &["old_app:new_secret".to_string()]
        );
        let decrypted = crate::crypto::record_field::decrypt(
            &encryption_keys,
            COLLECTION_NAME,
            &bot.id,
            &bot.user_id,
            "bot_token_encrypted",
            Some(3),
            &rebuilt,
        )
        .await
        .unwrap();
        assert_eq!(
            std::str::from_utf8(&decrypted).unwrap(),
            "old_app:new_secret"
        );
    }

    #[tokio::test]
    async fn rebuilds_composite_bot_token_when_both_lark_credentials_change() {
        let encryption_keys = test_encryption_keys();
        let http_client = reqwest::Client::new();
        let seen_tokens = Arc::new(Mutex::new(Vec::new()));
        let adapter = RecordingAdapter {
            seen_tokens: seen_tokens.clone(),
        };
        let bot = make_lark_bot(&encryption_keys, "old_app:old_secret").await;
        let params = UpdateBotParams {
            x_events: None,
            bot_token: None,
            label: None,
            verification_token: None,
            encrypt_key: SecretPatch::Unchanged,
            app_id: Some("new_app"),
            app_secret: Some("new_secret"),
        };

        let rebuilt =
            maybe_rebuild_bot_token(&encryption_keys, &http_client, &adapter, &bot, &params)
                .await
                .unwrap()
                .unwrap();

        assert_eq!(
            seen_tokens.lock().unwrap().as_slice(),
            &["new_app:new_secret".to_string()]
        );
        let decrypted = crate::crypto::record_field::decrypt(
            &encryption_keys,
            COLLECTION_NAME,
            &bot.id,
            &bot.user_id,
            "bot_token_encrypted",
            Some(3),
            &rebuilt,
        )
        .await
        .unwrap();
        assert_eq!(
            std::str::from_utf8(&decrypted).unwrap(),
            "new_app:new_secret"
        );
    }

    #[tokio::test]
    async fn leaves_composite_bot_token_unchanged_when_lark_credentials_are_not_patched() {
        let encryption_keys = test_encryption_keys();
        let http_client = reqwest::Client::new();
        let seen_tokens = Arc::new(Mutex::new(Vec::new()));
        let adapter = RecordingAdapter {
            seen_tokens: seen_tokens.clone(),
        };
        let bot = make_lark_bot(&encryption_keys, "old_app:old_secret").await;
        let params = UpdateBotParams {
            x_events: None,
            bot_token: None,
            label: Some("New Label"),
            verification_token: None,
            encrypt_key: SecretPatch::Unchanged,
            app_id: None,
            app_secret: None,
        };

        let rebuilt =
            maybe_rebuild_bot_token(&encryption_keys, &http_client, &adapter, &bot, &params)
                .await
                .unwrap();

        assert!(rebuilt.is_none());
        assert!(seen_tokens.lock().unwrap().is_empty());
    }

    // ---- parse_lark_bot_credentials ----

    #[test]
    fn parse_lark_bot_credentials_valid_format() {
        let (app_id, app_secret) = parse_lark_bot_credentials("cli_abc123:secret_xyz").unwrap();
        assert_eq!(app_id, "cli_abc123");
        assert_eq!(app_secret, "secret_xyz");
    }

    #[test]
    fn parse_lark_bot_credentials_multiple_colons() {
        // split_once splits at the first colon, so the secret can contain colons
        let (app_id, app_secret) = parse_lark_bot_credentials("app:secret:with:colons").unwrap();
        assert_eq!(app_id, "app");
        assert_eq!(app_secret, "secret:with:colons");
    }

    #[test]
    fn parse_lark_bot_credentials_empty_app_id() {
        let (app_id, app_secret) = parse_lark_bot_credentials(":secret").unwrap();
        assert_eq!(app_id, "");
        assert_eq!(app_secret, "secret");
    }

    #[test]
    fn parse_lark_bot_credentials_empty_secret() {
        let (app_id, app_secret) = parse_lark_bot_credentials("app_id:").unwrap();
        assert_eq!(app_id, "app_id");
        assert_eq!(app_secret, "");
    }

    #[test]
    fn parse_lark_bot_credentials_missing_colon_returns_error() {
        let result = parse_lark_bot_credentials("no_colon_here");
        assert!(result.is_err());
    }

    #[test]
    fn parse_lark_bot_credentials_empty_string_returns_error() {
        let result = parse_lark_bot_credentials("");
        assert!(result.is_err());
    }

    // ---- SecretPatch ----

    #[test]
    fn secret_patch_unchanged_is_copy() {
        let patch = SecretPatch::Unchanged;
        let _copy = patch; // SecretPatch is Copy
        assert!(matches!(_copy, SecretPatch::Unchanged));
    }

    #[test]
    fn secret_patch_variants_are_distinct() {
        let unchanged = SecretPatch::Unchanged;
        let clear = SecretPatch::Clear;
        let set = SecretPatch::Set("value");

        assert!(matches!(unchanged, SecretPatch::Unchanged));
        assert!(matches!(clear, SecretPatch::Clear));
        assert!(matches!(set, SecretPatch::Set("value")));
    }

    // ---- maybe_rebuild_bot_token (non-lark platform) ----

    #[tokio::test]
    async fn maybe_rebuild_returns_none_for_non_lark_platform() {
        let encryption_keys = test_encryption_keys();
        let http_client = reqwest::Client::new();

        // Use a Telegram adapter instead of Lark
        struct TelegramAdapter;

        #[async_trait::async_trait]
        impl PlatformAdapter for TelegramAdapter {
            fn media_capabilities(&self) -> crate::services::channel_platform::MediaCapabilities {
                crate::services::channel_platform::MediaCapabilities::NONE
            }
            fn outbound_capabilities(
                &self,
            ) -> crate::services::channel_platform::OutboundCapabilities {
                crate::services::channel_platform::OutboundCapabilities::NONE
            }
            fn platform_id(&self) -> &str {
                "telegram"
            }

            async fn verify_webhook(
                &self,
                _bot: &ChannelBot,
                _secrets: Option<&crate::services::channel_platform::PlatformVerifySecrets>,
                _headers: &axum::http::HeaderMap,
                _body: &[u8],
            ) -> AppResult<()> {
                unimplemented!()
            }

            async fn parse_inbound(&self, _body: &[u8]) -> AppResult<Vec<InboundMessage>> {
                unimplemented!()
            }

            async fn send_reply(
                &self,
                _http: &reqwest::Client,
                credentials: &crate::services::channel_platform::BotCredentials<'_>,
                _conversation_id: &str,
                _reply: &OutboundReply,
            ) -> AppResult<Option<String>> {
                let _bot_token = credentials.token;
                unimplemented!()
            }

            async fn register_webhook(
                &self,
                _http: &reqwest::Client,
                _bot_token: &str,
                _webhook_url: &str,
                _secret: &str,
            ) -> AppResult<()> {
                unimplemented!()
            }

            async fn verify_bot_token(
                &self,
                _http: &reqwest::Client,
                credentials: &crate::services::channel_platform::BotCredentials<'_>,
            ) -> AppResult<BotIdentity> {
                let _bot_token = credentials.token;
                unimplemented!()
            }
        }

        let adapter = TelegramAdapter;
        let mut bot = make_lark_bot(&encryption_keys, "some_token").await;
        bot.platform = "telegram".to_string();

        let params = UpdateBotParams {
            x_events: None,
            bot_token: None,
            label: None,
            verification_token: None,
            encrypt_key: SecretPatch::Unchanged,
            app_id: Some("new_app"),
            app_secret: Some("new_secret"),
        };

        let result =
            maybe_rebuild_bot_token(&encryption_keys, &http_client, &adapter, &bot, &params)
                .await
                .unwrap();

        assert!(result.is_none());
    }

    // ---- decrypt_bot_token ----

    #[tokio::test]
    async fn bot_token_decode_error_omits_plaintext() {
        let keys = test_encryption_keys();
        let mut bot = make_lark_bot(&keys, "fixture").await;
        bot.bot_token_encrypted = hex::decode(historical::INVALID_UTF8_TOKEN).unwrap();
        bot.secret_context_versions.remove("bot_token_encrypted");
        let error = decrypt_bot_token(&keys, &bot).await.unwrap_err();
        assert!(matches!(&error, AppError::Internal(message) if message.contains("invalid UTF-8")));
        for output in [
            error.to_string(),
            format!("{error:?}"),
            format!("{error:#?}"),
        ] {
            assert!(!output.contains("fixture-private-bot-token"));
        }
    }

    #[tokio::test]
    async fn decrypt_bot_token_roundtrips() {
        let encryption_keys = test_encryption_keys();
        let bot = make_lark_bot(&encryption_keys, "test_app:test_secret").await;
        let decrypted: zeroize::Zeroizing<String> =
            decrypt_bot_token(&encryption_keys, &bot).await.unwrap();
        assert_eq!(decrypted.as_str(), "test_app:test_secret");
    }

    // ---- webhook_secret_hash properties ----

    #[test]
    fn webhook_secret_hash_is_64_hex_chars() {
        let raw = crate::crypto::token::generate_random_token();
        let hash = hex::encode(Sha256::digest(raw.as_bytes()));
        assert_eq!(hash.len(), 64);
        // all chars are hex
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
