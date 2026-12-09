use std::collections::HashMap;
use std::future::IntoFuture;

use chrono::{Duration, Utc};
use futures::TryStreamExt;
use mongodb::bson::{self, doc};
use mongodb::options::ReturnDocument;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::crypto::aes::EncryptionKeys;
use crate::errors::{AppError, AppResult};
use crate::models::oauth_flow_kind::OAuthFlowKind;
use crate::models::oauth_state::{COLLECTION_NAME as OAUTH_STATES, OAuthState};
use crate::models::provider_config::{COLLECTION_NAME as PROVIDER_CONFIGS, ProviderConfig};
use crate::models::security_effect_intent::SecurityEffectIntent;
use crate::models::user_api_key::{COLLECTION_NAME as USER_API_KEYS, UserApiKey};
use crate::models::user_provider_token::{COLLECTION_NAME, UserProviderToken};
use crate::services::connection_expiry_service::{self, ConnectionExpiryNotifier};
use crate::services::coordination_service::{self, ClusterLeaseRuntime, LeaseStore};
use crate::services::oauth_flow;
use crate::services::user_credentials_service;

/// Decrypted token ready for injection.
pub struct DecryptedProviderToken {
    pub token_type: String,
    pub access_token: Option<zeroize::Zeroizing<String>>,
    pub api_key: Option<zeroize::Zeroizing<String>>,
}

/// Outcome of an OAuth/device-code callback, regardless of write path.
///
/// `connection_id` is `Some` when the multi-connection write path was
/// taken (token landed on a `UserApiKey` row by connection_id, bypassing
/// `user_provider_tokens`). `None` means the legacy write path ran:
/// a new `UserProviderToken` was inserted and the caller may want to
/// run the legacy `sync_provider_token_to_api_keys` fanout afterwards.
pub struct OAuthCallbackOutcome {
    pub user_id: String,
    /// The provider this OAuth flow targeted. Carried so callers don't
    /// need to refetch from the route or the (now-consumed) `OAuthState`.
    /// Currently unused by in-tree callers (they have the route param)
    /// but kept for future audit/log emission and downstream callers.
    #[allow(dead_code)]
    pub provider_config_id: String,
    pub connection_id: Option<String>,
}

async fn insert_oauth_state(
    db: &mongodb::Database,
    state: &OAuthState,
    owner_id: &str,
    audit: Option<&SecurityEffectIntent>,
) -> AppResult<()> {
    if state.connection_id.is_none() && audit.is_none() {
        db.collection::<OAuthState>(OAUTH_STATES)
            .insert_one(state)
            .await?;
        return Ok(());
    }
    let context = (db, state, owner_id, audit);
    super::service_history::transaction::run_send(db, &context, |tx, context| {
        Box::pin(async move {
            super::api_key_mutation_service::transaction_result(
                insert_oauth_state_in_session(tx, context).await,
            )
        })
    })
    .await
    .map_err(super::api_key_mutation_service::map_transaction_error)
}

async fn insert_oauth_state_in_session(
    tx: &mut super::service_history::transaction::Transaction,
    context: &(
        &mongodb::Database,
        &OAuthState,
        &str,
        Option<&SecurityEffectIntent>,
    ),
) -> AppResult<()> {
    let &(db, state, owner, audit) = context;
    if let Some(connection_id) = &state.connection_id {
        let key = super::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
                .find_one(doc! {"connection_id":connection_id,"user_id":owner,"provider_config_id":&state.provider_config_id})
                .session(&mut *tx).await?
                .ok_or_else(||AppError::NotFound("OAuth connection key not found".into()))?;
        if !super::service_history::mutation::fence_backing_reference(
            db,
            USER_API_KEYS,
            &key.id,
            owner,
            &mut *tx,
        )
        .await?
        {
            return Err(AppError::NotFound("OAuth connection key not found".into()));
        }
    }
    db.collection::<OAuthState>(OAUTH_STATES)
        .insert_one(state)
        .session(&mut **tx)
        .await?;
    if let Some(audit) = audit {
        super::security_effect_service::enqueue_in_session(db, tx, std::slice::from_ref(audit))
            .await?;
    }
    Ok(())
}

/// Summary for listing (no decrypted tokens).
#[derive(Debug, serde::Serialize)]
pub struct UserProviderTokenSummary {
    pub provider_config_id: String,
    pub provider_name: String,
    pub provider_slug: String,
    pub provider_type: String,
    pub token_type: String,
    pub status: String,
    pub label: Option<String>,
    pub gateway_url: Option<String>,
    pub expires_at: Option<String>,
    pub last_used_at: Option<String>,
    pub connected_at: String,
    pub metadata: Option<HashMap<String, String>>,
}

const OAUTH_PROVIDER_NOT_CONFIGURED_MESSAGE: &str =
    "This provider is not configured for OAuth yet. Please contact your admin.";
pub const CHAT_CONNECT_STATE_PREFIX: &str = "1cc_";

pub struct OAuthInitiateResult {
    pub authorization_url: String,
    pub attempt_nonce: Option<String>,
    pub state_id: String,
    pub launch_proof: Zeroizing<String>,
}

crate::errors::redacted_debug!(OAuthInitiateResult);

/// Return the canonical UUID-v4 nonce embedded in a chat-connect state id.
/// Other state formats, including every legacy bare UUID, return `None`.
pub fn chat_attempt_nonce_from_state(state: &str) -> Option<&str> {
    let nonce = state.strip_prefix(CHAT_CONNECT_STATE_PREFIX)?;
    let parsed = Uuid::parse_str(nonce).ok()?;
    if parsed.get_version() == Some(uuid::Version::Random) && parsed.to_string() == nonce {
        Some(nonce)
    } else {
        None
    }
}

/// Maximum size of a caller-supplied scope list before parsing and allocation.
const MAX_SCOPE_INPUT_BYTES: usize = 16 * 1024;
/// Maximum length of a single scope string.
const MAX_SCOPE_LENGTH: usize = 256;

/// Parse a user-supplied scope string into a list of individual scopes.
///
/// Accepts comma- or whitespace-separated scopes and trims empty entries.
/// Returns `Ok(vec![])` when `raw` is empty or `None`, which is indistinguishable
/// from "no additional scopes" for the caller — the merged result will fall back
/// to `provider.default_scopes`.
///
/// Validation:
/// - The raw scope list is at most [`MAX_SCOPE_INPUT_BYTES`] bytes.
/// - Each scope is at most [`MAX_SCOPE_LENGTH`] characters.
/// - Each scope must match `[A-Za-z0-9._:/~+*=-]+` (RFC 6749 §3.3 permits
///   a broader set, but this covers every known OAuth scope format including
///   Google (`https://.../auth/drive.readonly`), Lark (`contact:contact.base:readonly`),
///   GitHub (`repo`, `read:org`), Atlassian (`read:jira-work`), etc.).
pub fn parse_additional_scopes(raw: Option<&str>) -> AppResult<Vec<String>> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    if raw.len() > MAX_SCOPE_INPUT_BYTES {
        return Err(AppError::ValidationError(format!(
            "OAuth scope list exceeds {MAX_SCOPE_INPUT_BYTES} bytes"
        )));
    }
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(Vec::new());
    }

    let scopes: Vec<String> = raw
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();

    for scope in &scopes {
        if scope.len() > MAX_SCOPE_LENGTH {
            return Err(AppError::ValidationError(format!(
                "OAuth scope exceeds {MAX_SCOPE_LENGTH} characters"
            )));
        }
        if !scope.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '.' | '_' | ':' | '/' | '~' | '+' | '*' | '=' | '-')
        }) {
            return Err(AppError::ValidationError(format!(
                "OAuth scope contains invalid characters: {scope}"
            )));
        }
    }

    Ok(scopes)
}

/// Merge a provider's default scopes with user-supplied additional scopes.
///
/// Preserves the order of `default_scopes` first, then appends any additional
/// scope not already present. Deduplication is case-sensitive (OAuth scopes are
/// case-sensitive per RFC 6749 §3.3).
fn merge_scopes(default_scopes: Option<&Vec<String>>, additional_scopes: &[String]) -> Vec<String> {
    let mut merged: Vec<String> = default_scopes.cloned().unwrap_or_default();
    for scope in additional_scopes {
        if !merged.iter().any(|existing| existing == scope) {
            merged.push(scope.clone());
        }
    }
    merged
}

/// Resolve the space-joined `scope` value to send to the provider, or `None`
/// to omit the parameter entirely. Single source of truth shared by the OAuth
/// and device-code initiate paths (NyxID#917).
///
/// Precedence:
/// 1. `scope_override` present (from the scope-picker UI) → use it verbatim,
///    bypassing the default merge so the user can drop a default. An empty
///    override returns `None` (omit the param; let the provider apply its own
///    minimum) rather than emitting a malformed empty `scope`.
/// 2. No override, no additional scopes → the provider's `default_scopes`
///    verbatim (emitting an empty string when defaults are `Some(vec![])`, to
///    stay byte-identical with the pre-feature behavior).
/// 3. No override, with additional scopes → default-merge + dedupe (legacy
///    additive `--scope` / `scope=` callers).
fn resolve_scope_param(
    default_scopes: Option<&Vec<String>>,
    additional_scopes: &[String],
    scope_override: Option<&[String]>,
) -> Option<String> {
    if let Some(ov) = scope_override {
        if ov.is_empty() {
            None
        } else {
            Some(ov.join(" "))
        }
    } else if additional_scopes.is_empty() {
        default_scopes.map(|scopes| scopes.join(" "))
    } else {
        Some(merge_scopes(default_scopes, additional_scopes).join(" "))
    }
}

/// Validate that a given provider supports user-supplied additional scopes.
///
/// Only providers that need/accept scopes should receive them:
/// - Providers with `supports_oauth_scopes: false` reject non-empty scopes.
/// - Other `oauth2` providers accept scopes (RFC 6749 §3.3).
/// - `device_code` providers using `rfc8628` format accept scopes.
/// - `device_code` providers using `openai` format do **not** accept a `scope`
///   parameter — scopes are baked into the client registration (e.g., Codex).
///   Forwarding a scope value here would turn a previously working connect
///   into a provider-side failure.
///
/// An empty `additional_scopes` slice is always allowed, so existing default
/// behavior is preserved on every code path.
pub(crate) fn ensure_additional_scopes_supported(
    provider: &ProviderConfig,
    additional_scopes: &[String],
) -> AppResult<()> {
    if additional_scopes.is_empty() {
        return Ok(());
    }

    if !provider.supports_oauth_scopes {
        return Err(AppError::ValidationError(
            "This provider does not accept OAuth scopes".to_string(),
        ));
    }

    match provider.provider_type.as_str() {
        "oauth2" => Ok(()),
        "device_code" => {
            if provider.device_code_format == "openai" {
                Err(AppError::ValidationError(
                    "This provider's device code endpoint does not accept additional OAuth scopes \
                     (OpenAI-format device code providers ignore the `scope` parameter). \
                     Remove the extra scopes and try again."
                        .to_string(),
                ))
            } else {
                Ok(())
            }
        }
        other => Err(AppError::ValidationError(format!(
            "Provider type '{other}' does not support OAuth scopes"
        ))),
    }
}

fn build_telegram_identity_metadata(
    data: &crate::crypto::telegram::TelegramLoginData,
) -> HashMap<String, String> {
    let mut metadata = HashMap::new();
    metadata.insert("telegram_user_id".to_string(), data.id.to_string());
    metadata.insert("first_name".to_string(), data.first_name.clone());
    if let Some(ref ln) = data.last_name {
        metadata.insert("last_name".to_string(), ln.clone());
    }
    if let Some(ref un) = data.username {
        metadata.insert("username".to_string(), un.clone());
    }
    if let Some(ref pu) = data.photo_url {
        metadata.insert("photo_url".to_string(), pu.clone());
    }
    metadata
}

fn build_telegram_identity_update_doc(
    metadata: &HashMap<String, String>,
    now: chrono::DateTime<Utc>,
) -> AppResult<bson::Document> {
    let metadata_bson = bson::to_bson(metadata)
        .map_err(|e| AppError::Internal(format!("Failed to serialize Telegram metadata: {e}")))?;

    Ok(doc! {
        "status": "active",
        "error_message": bson::Bson::Null,
        "metadata": metadata_bson,
        "updated_at": bson::DateTime::from_chrono(now),
        "state_version": {
            "$add": [{ "$ifNull": ["$state_version", 0_i64] }, 1_i64]
        },
    })
}

fn next_provider_token_state_version(existing: Option<&UserProviderToken>) -> AppResult<i64> {
    existing.map_or(Ok(1), |token| {
        token
            .state_version
            .checked_add(1)
            .ok_or_else(|| AppError::Internal("Provider token state version overflow".to_string()))
    })
}

fn normalize_telegram_bot_api_key(raw: &str) -> AppResult<String> {
    let normalized = raw.trim();
    if normalized.is_empty() {
        return Err(AppError::ValidationError(
            "Telegram bot token must not be empty".to_string(),
        ));
    }
    if normalized.chars().any(char::is_whitespace) {
        return Err(AppError::ValidationError(
            "Telegram bot token must not contain whitespace".to_string(),
        ));
    }
    if normalized.contains('/')
        || normalized.contains('\\')
        || normalized.contains('?')
        || normalized.contains('#')
        || normalized.contains('\0')
        || normalized.contains('%')
        || normalized.contains("..")
    {
        return Err(AppError::ValidationError(
            "Telegram bot token contains invalid characters".to_string(),
        ));
    }

    Ok(normalized.to_string())
}

async fn get_active_telegram_widget_provider(
    db: &mongodb::Database,
    provider_id: &str,
) -> AppResult<ProviderConfig> {
    let provider = db
        .collection::<ProviderConfig>(PROVIDER_CONFIGS)
        .find_one(doc! { "_id": provider_id, "is_active": true })
        .await?
        .ok_or_else(|| AppError::NotFound("Provider not found or inactive".to_string()))?;

    if provider.provider_type != "telegram_widget" {
        return Err(AppError::BadRequest(
            "This provider requires Telegram Login Widget connection".to_string(),
        ));
    }

    Ok(provider)
}

fn ensure_oauth_provider_configured(provider: &ProviderConfig) -> AppResult<()> {
    super::apex_oauth_service::validate_method(provider)?;
    // URLs are always required regardless of credential mode
    if provider.authorization_url.is_none() || provider.token_url.is_none() {
        return Err(AppError::BadRequest(
            OAUTH_PROVIDER_NOT_CONFIGURED_MESSAGE.to_string(),
        ));
    }

    // For "user" or "both" modes, URLs alone are sufficient (users bring their own credentials)
    // For "admin" (default), admin-level credentials are also required
    if provider.credential_mode != "user"
        && provider.credential_mode != "both"
        && !user_credentials_service::provider_has_admin_oauth_credentials(provider)
    {
        return Err(AppError::BadRequest(
            OAUTH_PROVIDER_NOT_CONFIGURED_MESSAGE.to_string(),
        ));
    }

    Ok(())
}

/// Store an API key for a provider.
pub async fn store_api_key(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    provider_id: &str,
    api_key: &str,
    label: Option<&str>,
    gateway_url: Option<&str>,
) -> AppResult<UserProviderToken> {
    store_api_key_with_audit(
        db,
        encryption_keys,
        user_id,
        provider_id,
        api_key,
        label,
        gateway_url,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn store_api_key_with_audit(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    provider_id: &str,
    api_key: &str,
    label: Option<&str>,
    gateway_url: Option<&str>,
    audit: Option<&SecurityEffectIntent>,
) -> AppResult<UserProviderToken> {
    // Verify provider exists and is active
    let provider = db
        .collection::<ProviderConfig>(PROVIDER_CONFIGS)
        .find_one(doc! { "_id": provider_id, "is_active": true })
        .await?
        .ok_or_else(|| AppError::NotFound("Provider not found or inactive".to_string()))?;

    if provider.provider_type != "api_key" {
        return Err(AppError::BadRequest(
            "This provider requires OAuth connection, not an API key".to_string(),
        ));
    }

    let api_key_to_store = Zeroizing::new(if provider.slug == "telegram-bot" {
        normalize_telegram_bot_api_key(api_key)?
    } else {
        if api_key.is_empty() {
            return Err(AppError::ValidationError(
                "API key must not be empty".to_string(),
            ));
        }
        api_key.to_string()
    });

    // Check if user already has a token for this provider (including revoked)
    let lifecycle_owner = super::erasure_admission::credential_owner(db, user_id).await?;
    let mut tx = db.client().start_session().await?;
    tx.start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .write_concern(mongodb::options::WriteConcern::majority())
        .await?;
    let result = store_api_key_in_session(
        db,
        encryption_keys,
        user_id,
        provider_id,
        &api_key_to_store,
        label,
        gateway_url,
        &lifecycle_owner,
        audit,
        &mut tx,
    )
    .await;
    super::org_membership_authority::finish(tx, result).await
}

#[allow(clippy::too_many_arguments)]
async fn store_api_key_in_session(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    provider_id: &str,
    api_key_to_store: &str,
    label: Option<&str>,
    gateway_url: Option<&str>,
    lifecycle_owner: &str,
    audit: Option<&SecurityEffectIntent>,
    tx: &mut mongodb::ClientSession,
) -> AppResult<UserProviderToken> {
    super::erasure_admission::fence_credential_target_in_session(
        db,
        user_id,
        lifecycle_owner,
        &mut *tx,
    )
    .await?;
    let existing = db
        .collection::<UserProviderToken>(COLLECTION_NAME)
        .find_one(doc! {
            "user_id": user_id,
            "provider_config_id": provider_id,
        })
        .sort(doc! { "updated_at": -1_i32 })
        .session(&mut *tx)
        .await?;

    let now = Utc::now();
    use super::credential_record_service as records;
    let id = existing
        .as_ref()
        .map(|row| row.id.clone())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let mut versions = std::collections::BTreeMap::new();
    let encrypted = records::encrypt(
        encryption_keys,
        COLLECTION_NAME,
        &id,
        user_id,
        "api_key_encrypted",
        api_key_to_store.as_bytes(),
    )
    .await?;
    records::mark_version(&mut versions, encryption_keys, "api_key_encrypted");

    if let Some(existing_token) = existing {
        // Update existing token
        let mut set_doc = doc! {
            "api_key_encrypted": bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes: encrypted,
            },
            "status": "active",
            "token_type": "api_key",
            "access_token_encrypted": bson::Bson::Null,
            "refresh_token_encrypted": bson::Bson::Null,
            "credential_user_id": bson::Bson::Null,
            "expires_at": bson::Bson::Null,
            "token_scopes": bson::Bson::Null,
            "secret_context_versions":{"$literal":bson::to_bson(&versions).map_err(|_|AppError::Internal("Invalid credential version map".into()))?},
            "label": {"$literal":label},
            "error_message": bson::Bson::Null,
            "updated_at": bson::DateTime::from_chrono(now),
        };
        match gateway_url {
            Some(url) => {
                set_doc.insert("gateway_url", url);
            }
            None => {
                set_doc.insert("gateway_url", bson::Bson::Null);
            }
        }
        set_doc.insert(
            "state_version",
            doc! { "$add": [{ "$ifNull": ["$state_version", 0_i64] }, 1_i64] },
        );
        let changed = db
            .collection::<UserProviderToken>(COLLECTION_NAME)
            .update_one(
                doc! { "_id": &existing_token.id },
                vec![doc! { "$set": set_doc }],
            )
            .session(&mut *tx)
            .await?;

        let updated = db
            .collection::<UserProviderToken>(COLLECTION_NAME)
            .find_one(doc! { "_id": &existing_token.id })
            .session(&mut *tx)
            .await?
            .ok_or_else(|| AppError::Internal("Token disappeared after update".to_string()))?;

        if changed.matched_count != 1 {
            return Err(AppError::Internal("Token disappeared after update".into()));
        }
        if changed.modified_count == 1
            && let Some(audit) = audit
        {
            super::security_effect_service::enqueue_in_session(db, tx, std::slice::from_ref(audit))
                .await?;
        }
        return Ok(updated);
    }

    let token = UserProviderToken {
        secret_context_versions: versions,
        id,
        user_id: user_id.to_string(),
        provider_config_id: provider_id.to_string(),
        connection_id: None,
        credential_user_id: None,
        token_type: "api_key".to_string(),
        access_token_encrypted: None,
        refresh_token_encrypted: None,
        token_scopes: None,
        expires_at: None,
        api_key_encrypted: Some(encrypted),
        status: "active".to_string(),
        state_version: 1,
        last_refreshed_at: None,
        last_used_at: None,
        error_message: None,
        label: label.map(String::from),
        metadata: None,
        gateway_url: gateway_url.map(String::from),
        created_at: now,
        updated_at: now,
    };

    db.collection::<UserProviderToken>(COLLECTION_NAME)
        .insert_one(&token)
        .session(&mut *tx)
        .await?;

    if let Some(audit) = audit {
        super::security_effect_service::enqueue_in_session(db, tx, std::slice::from_ref(audit))
            .await?;
    }
    tracing::info!(
        user_id = %user_id,
        provider_id = %provider_id,
        "API key stored for provider"
    );

    Ok(token)
}

/// Return the Telegram bot username needed to render the Login Widget.
///
/// Verifies that the provider is an active Telegram Login Widget provider and
/// that the required bot configuration exists.
pub async fn get_telegram_connect_bot_username(
    db: &mongodb::Database,
    provider_id: &str,
) -> AppResult<String> {
    let provider = get_active_telegram_widget_provider(db, provider_id).await?;

    let bot_username = provider
        .client_id_param_name
        .as_deref()
        .ok_or_else(|| {
            AppError::BadRequest(
                "Telegram bot username not configured for this provider".to_string(),
            )
        })
        .and_then(crate::services::provider_service::normalize_telegram_bot_username)?;
    if provider.client_secret_encrypted.is_none() {
        return Err(AppError::BadRequest(
            "Telegram bot token not configured for this provider".to_string(),
        ));
    }

    Ok(bot_username)
}

/// Verify Telegram Login Widget callback data and persist the resulting
/// identity metadata for the user.
pub async fn connect_telegram_widget(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    provider_id: &str,
    data: &crate::crypto::telegram::TelegramLoginData,
) -> AppResult<UserProviderToken> {
    let provider = get_active_telegram_widget_provider(db, provider_id).await?;

    let bot_token_enc = provider.client_secret_encrypted.as_ref().ok_or_else(|| {
        AppError::BadRequest("Telegram bot token not configured for this provider".to_string())
    })?;
    let bot_token_bytes = super::credential_record_service::CredentialRecord::provider(&provider)
        .decrypt(encryption_keys, "client_secret_encrypted", bot_token_enc)
        .await?;
    let bot_token = std::str::from_utf8(bot_token_bytes.as_slice())
        .map_err(|e| AppError::Internal(format!("Failed to decode bot token: {e}")))?;

    crate::crypto::telegram::verify_telegram_login(bot_token, data)?;

    store_telegram_identity(db, user_id, provider_id, data).await
}

/// Store a verified Telegram identity for a user.
///
/// Called only after the Telegram Login Widget callback has already been
/// verified. No tokens are stored — only the verified identity metadata.
async fn store_telegram_identity(
    db: &mongodb::Database,
    user_id: &str,
    provider_id: &str,
    data: &crate::crypto::telegram::TelegramLoginData,
) -> AppResult<UserProviderToken> {
    // Reuse revoked rows too so reconnects retain a monotone authorization
    // lineage instead of returning to version 1.
    let lifecycle_owner = super::erasure_admission::credential_owner(db, user_id).await?;
    let mut tx = db.client().start_session().await?;
    tx.start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .write_concern(mongodb::options::WriteConcern::majority())
        .await?;
    let result: AppResult<UserProviderToken> = async {
        super::erasure_admission::fence_credential_target_in_session(
            db,
            user_id,
            &lifecycle_owner,
            &mut tx,
        )
        .await?;
        let existing = db
            .collection::<UserProviderToken>(COLLECTION_NAME)
            .find_one(doc! {
                "user_id": user_id,
                "provider_config_id": provider_id,
            })
            .sort(doc! { "updated_at": -1_i32 })
            .session(&mut tx)
            .await?;

        let now = Utc::now();

        let metadata = build_telegram_identity_metadata(data);

        if let Some(existing_token) = existing {
            // Replace the full metadata object so stale optional fields do not survive reconnects.
            let set_doc = build_telegram_identity_update_doc(&metadata, now)?;

            db.collection::<UserProviderToken>(COLLECTION_NAME)
                .update_one(
                    doc! { "_id": &existing_token.id },
                    vec![doc! { "$set": set_doc }],
                )
                .session(&mut tx)
                .await?;

            let updated = db
                .collection::<UserProviderToken>(COLLECTION_NAME)
                .find_one(doc! { "_id": &existing_token.id })
                .session(&mut tx)
                .await?
                .ok_or_else(|| AppError::Internal("Token disappeared after update".to_string()))?;

            return Ok(updated);
        }

        let token = UserProviderToken {
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            user_id: user_id.to_string(),
            provider_config_id: provider_id.to_string(),
            connection_id: None,
            credential_user_id: None,
            token_type: "telegram_identity".to_string(),
            access_token_encrypted: None,
            refresh_token_encrypted: None,
            token_scopes: None,
            expires_at: None,
            api_key_encrypted: None,
            status: "active".to_string(),
            state_version: 1,
            last_refreshed_at: None,
            last_used_at: None,
            error_message: None,
            label: None,
            metadata: Some(metadata),
            gateway_url: None,
            created_at: now,
            updated_at: now,
        };

        db.collection::<UserProviderToken>(COLLECTION_NAME)
            .insert_one(&token)
            .session(&mut tx)
            .await?;

        tracing::info!(
            user_id = %user_id,
            provider_id = %provider_id,
            telegram_user_id = %data.id,
            "Telegram identity stored for provider"
        );

        Ok(token)
    }
    .await;
    super::org_membership_authority::finish(tx, result).await
}

/// Resolve product defaults from the owned connection, never a caller-supplied slug.
async fn google_product_for_connection(
    db: &mongodb::Database,
    owner_id: &str,
    provider: &ProviderConfig,
    connection_id: Option<&str>,
) -> AppResult<Option<super::google_workspace::GoogleProduct>> {
    use crate::models::downstream_service::{COLLECTION_NAME as SERVICES, DownstreamService};
    use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};

    if provider.slug != "google" {
        return Ok(None);
    }
    let Some(connection_id) = connection_id else {
        return Ok(None);
    };
    let key = crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
        .find_one(doc! {
            "connection_id": connection_id,
            "user_id": owner_id,
            "provider_config_id": &provider.id,
        })
        .await?
        .ok_or_else(|| AppError::NotFound("Google connection not found".into()))?;
    let service = crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
        .find_one(doc! { "api_key_id": &key.id, "user_id": owner_id })
        .await?;
    let Some(catalog_id) = service.and_then(|s| s.catalog_service_id) else {
        return Ok(None);
    };
    let catalog = db
        .collection::<DownstreamService>(SERVICES)
        .find_one(doc! { "_id": catalog_id, "provider_config_id": &provider.id })
        .await?;
    Ok(catalog.and_then(|s| super::google_workspace::GoogleProduct::from_slug(&s.slug)))
}

/// Initiate an OAuth2 authorization-code flow. Additional scopes extend the
/// product's defaults (or provider defaults for other services); an override
/// replaces them. A connection ID pins the callback to its UserApiKey. Legacy
/// flows without one write to UserProviderToken.
/// `on_behalf_of` selects the token owner; `redirect_path` selects the frontend
/// destination after the OAuth callback.
#[allow(clippy::too_many_arguments)]
pub async fn initiate_oauth_connect(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    base_url: &str,
    user_id: &str,
    provider_id: &str,
    on_behalf_of: Option<&str>,
    redirect_path: Option<&str>,
    additional_scopes: &[String],
    scope_override: Option<&[String]>,
    connection_id: Option<&str>,
    connect_link_id: Option<&str>,
    flow_kind: Option<OAuthFlowKind>,
    app_return_uri: Option<&str>,
) -> AppResult<OAuthInitiateResult> {
    initiate_oauth_connect_with_audit(
        db,
        encryption_keys,
        base_url,
        user_id,
        provider_id,
        on_behalf_of,
        redirect_path,
        additional_scopes,
        scope_override,
        connection_id,
        connect_link_id,
        flow_kind,
        app_return_uri,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn initiate_oauth_connect_with_audit(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    base_url: &str,
    user_id: &str,
    provider_id: &str,
    on_behalf_of: Option<&str>,
    redirect_path: Option<&str>,
    additional_scopes: &[String],
    scope_override: Option<&[String]>,
    connection_id: Option<&str>,
    connect_link_id: Option<&str>,
    flow_kind: Option<OAuthFlowKind>,
    app_return_uri: Option<&str>,
    audit: Option<&SecurityEffectIntent>,
) -> AppResult<OAuthInitiateResult> {
    let provider = db
        .collection::<ProviderConfig>(PROVIDER_CONFIGS)
        .find_one(doc! { "_id": provider_id, "is_active": true })
        .await?
        .ok_or_else(|| AppError::NotFound("Provider not found or inactive".to_string()))?;

    if provider.provider_type != "oauth2" {
        return Err(AppError::BadRequest(
            "This provider uses API keys, not OAuth".to_string(),
        ));
    }

    oauth_flow::validate_authorization_nonce_config(
        provider.authorization_nonce_required,
        provider.authorization_url.as_deref(),
        provider.client_id_param_name.as_deref(),
    )?;

    oauth_flow::validate_oauth_resource_config(
        &provider.provider_type,
        &provider.slug,
        provider.oauth_resource.as_deref(),
        provider.authorization_url.as_deref(),
        provider.extra_auth_params.as_ref(),
        provider.client_id_param_name.as_deref(),
    )?;

    let provider =
        super::ifttt_oauth_service::ensure_registered(db, encryption_keys, base_url, provider)
            .await?;
    ensure_oauth_provider_configured(&provider)?;
    ensure_additional_scopes_supported(&provider, additional_scopes)?;
    // A non-empty override is still subject to the same provider-type guard
    // (e.g. an `openai`-format device-code provider would reject it). An empty
    // override is the user clearing every scope — allowed; the provider then
    // decides at consent time.
    if let Some(ov) = scope_override {
        ensure_additional_scopes_supported(&provider, ov)?;
    }

    let authorization_url = provider
        .authorization_url
        .as_ref()
        .expect("OAuth provider configuration checked above");

    // Multi-connection: if the caller threaded a `connection_id`, look for
    // BYO Custom App credentials on that connection's `UserApiKey` first.
    // When present they replace the single-row `user_provider_credentials`
    // lookup — required for multi-Custom-App Lark / Feishu, since the
    // legacy table only holds one (client_id, secret) pair per
    // `(user, provider)`. Falls through to `resolve_oauth_credentials`
    // for legacy connections, codex-style provider-owned device-code
    // flows, and "both"-mode adds without BYO.
    // Durable client-source override (fixes "NyxID managed is advisory only"):
    // a connection pinned to `credential_source = "platform"` MUST resolve the
    // provider's shared credentials and never fall through "both"-mode
    // precedence to the user's own BYO row. Reconnect inherits this because it
    // threads the same connection_id.
    let pinned_source = match connection_id {
        Some(conn_id) => {
            user_credentials_service::connection_credential_source(db, conn_id).await?
        }
        None => None,
    };

    let mut used_connection_byo = false;
    let mut used_platform = false;
    let resolved = if pinned_source.as_deref() == Some("platform") {
        used_platform = true;
        user_credentials_service::resolve_platform_oauth_credentials(encryption_keys, &provider)
            .await?
    } else if let Some(conn_id) = connection_id
        && let Some(conn_creds) = user_credentials_service::resolve_connection_oauth_credentials(
            db,
            encryption_keys,
            conn_id,
        )
        .await?
    {
        used_connection_byo = true;
        conn_creds
    } else {
        user_credentials_service::resolve_oauth_credentials(db, encryption_keys, &provider, user_id)
            .await?
    };

    let google_product = google_product_for_connection(
        db,
        on_behalf_of.unwrap_or(user_id),
        &provider,
        connection_id,
    )
    .await?;
    let apex_resource =
        super::apex_oauth_service::connection_resource(db, &provider, connection_id).await?;
    let default_scopes = apex_resource
        .as_ref()
        .map(|r| r.default_scopes.clone())
        .or_else(|| {
            google_product
                .map(|product| product.default_scopes())
                .or_else(|| provider.default_scopes.clone())
        });
    let scope_param = provider
        .supports_oauth_scopes
        .then(|| resolve_scope_param(default_scopes.as_ref(), additional_scopes, scope_override))
        .flatten();
    if let Some(product) = google_product {
        product.validate_scopes(scope_param.as_deref())?;
    }
    if provider.slug == super::ifttt_oauth_service::PROVIDER_SLUG
        && scope_param.as_deref() != Some("mcp")
    {
        return Err(AppError::ValidationError(
            "IFTTT OAuth requires the mcp scope".into(),
        ));
    }

    // Platform-client scope allowlist (spec D5/B4): a request riding NyxID's
    // shared platform OAuth app may only ask for vetted scopes. BYO flows
    // stay free-form — connection-level Custom Apps set `used_connection_byo`,
    // legacy user-level creds set `credential_user_id`. Enforced against the
    // exact scope string the redirect would carry (`resolve_scope_param`).
    let is_platform_flow =
        used_platform || (!used_connection_byo && resolved.credential_user_id.is_none());
    if is_platform_flow
        && let Some(allowlist) =
            crate::services::scope_catalog::platform_scope_allowlist(&provider.slug)
        && let Some(scope_str) = scope_param.as_deref()
    {
        let disallowed: Vec<&str> = scope_str
            .split_whitespace()
            .filter(|s| !allowlist.contains(s))
            .collect();
        if !disallowed.is_empty() {
            return Err(AppError::ValidationError(format!(
                "The scope(s) {} are not enabled for NyxID's shared {} OAuth app. \
                 Connect with your own OAuth app to request them.",
                disallowed.join(", "),
                provider.name
            )));
        }
    }

    // Durable BYO provenance (spec D1/B3): a multi-connection add that
    // resolved legacy provider-level BYO credentials embeds them onto the
    // connection's UserApiKey before redirecting, so refresh and reconnect
    // keep using the client that issues this grant even if the legacy row
    // changes or a platform app is provisioned later.
    if let Some(conn_id) = connection_id
        && !used_connection_byo
        && resolved.credential_user_id.is_some()
    {
        crate::services::user_api_key_service::embed_byo_oauth_client_on_connection(
            db,
            encryption_keys,
            conn_id,
            &resolved.client_id,
            resolved.client_secret.as_deref().map(String::as_str),
        )
        .await?;
    }

    let mut apex_issuing_app =
        super::apex_oauth_service::issuing_app(&provider, &resolved.client_id)?;
    super::apex_oauth_service::validate_scopes(apex_resource.as_ref(), scope_param.as_deref())?;
    if let (Some(app), Some(resource)) = (&mut apex_issuing_app, &apex_resource) {
        app.catalog_service_id = Some(resource.catalog_service_id.clone());
    }
    let client_id = resolved.client_id;

    if flow_kind == Some(OAuthFlowKind::ChatConnect) && connection_id.is_none() {
        return Err(AppError::ValidationError(
            "Chat OAuth requires a connection key".to_string(),
        ));
    }

    // Chat state is self-discriminating so callback error routing never adds
    // a database lookup to a legacy missing-code path. All legacy states keep
    // their original bare UUID shape.
    let attempt_nonce =
        (flow_kind == Some(OAuthFlowKind::ChatConnect)).then(|| Uuid::new_v4().to_string());
    let state_id = match attempt_nonce.as_deref() {
        Some(nonce) => format!("{CHAT_CONNECT_STATE_PREFIX}{nonce}"),
        None => Uuid::new_v4().to_string(),
    };
    let now = Utc::now();
    let expires_at = now + Duration::minutes(10);

    // Generate PKCE code verifier if supported
    let code_verifier = if provider.supports_pkce {
        Some(Zeroizing::new(oauth_flow::generate_code_verifier()))
    } else {
        None
    };

    let authorization_nonce = provider.authorization_nonce_required.then(|| {
        use base64::Engine;
        use rand::RngCore;
        let mut bytes = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    });

    let launch_proof = Zeroizing::new(crate::crypto::token::generate_random_token());
    let mut oauth_state = OAuthState {
        apex_issuing_app,
        apex_revision: provider.client_assertion.as_ref().map(|c| c.revision),
        launch_proof_hash: Some(crate::crypto::token::hash_token(&launch_proof)),
        pending_callback: None,
        history_context: crate::services::service_history::context::current(),
        id: state_id.clone(),
        user_id: user_id.to_string(),
        provider_config_id: provider_id.to_string(),
        code_verifier: None,
        device_code_encrypted: None,
        user_code_encrypted: None,
        poll_interval: None,
        last_polled_at: None,
        target_user_id: on_behalf_of.map(String::from),
        credential_user_id: resolved.credential_user_id.clone(),
        redirect_path: redirect_path.map(String::from),
        app_return_uri: app_return_uri.map(String::from),
        flow_kind: flow_kind.map(|kind| kind.as_wire().to_string()),
        attempt_nonce: attempt_nonce.clone(),
        connection_id: connection_id.map(String::from),
        connect_link_id: connect_link_id.map(String::from),
        authorization_nonce: authorization_nonce.clone(),
        consumed: false,
        expires_at,
        created_at: now,
    };

    if let Some(verifier) = code_verifier.as_ref() {
        oauth_state.code_verifier = Some(
            super::oauth_state_record_service::encrypt(
                encryption_keys,
                &oauth_state,
                "code_verifier",
                verifier.as_bytes(),
            )
            .await?,
        );
    }

    insert_oauth_state(db, &oauth_state, on_behalf_of.unwrap_or(user_id), audit).await?;

    if let (Some(connection_id), Some(nonce)) = (connection_id, attempt_nonce.as_deref())
        && let Err(error) = crate::services::user_api_key_service::begin_chat_oauth_attempt(
            db,
            on_behalf_of.unwrap_or(user_id),
            connection_id,
            nonce,
        )
        .await
    {
        let _ = db
            .collection::<OAuthState>(OAUTH_STATES)
            .delete_one(doc! { "_id": &state_id })
            .await;
        return Err(error);
    }

    // Use the generic callback URL (matches the route registered for the callback)
    let callback_url = format!(
        "{}/api/v1/providers/callback",
        base_url.trim_end_matches('/')
    );

    let cid_param = oauth_flow::client_id_param_name(&provider);
    // Keep the historic unconditional '?' byte construction when disabled.
    // Enabled URLs have already been checked for nonce conflicts and fragments.
    let separator = if (provider.authorization_nonce_required || provider.oauth_resource.is_some())
        && authorization_url.contains('?')
    {
        if authorization_url.ends_with(['?', '&']) {
            ""
        } else {
            "&"
        }
    } else {
        "?"
    };
    let mut auth_url = format!(
        "{}{}{}={}&redirect_uri={}&response_type=code&state={}",
        authorization_url,
        separator,
        urlencoding::encode(cid_param),
        urlencoding::encode(&client_id),
        urlencoding::encode(&callback_url),
        urlencoding::encode(&state_id),
    );

    if oauth_flow::is_stripe_apps(&provider) {
        auth_url = auth_url.replace("&response_type=code", "");
    }

    // Scope resolution (NyxID#917) — see `resolve_scope_param`. `None` means
    // omit `scope` entirely; a `Some("")` is only produced for an admin-seeded
    // `default_scopes: Some(vec![])`, preserving the byte-identical
    // pre-feature URL.
    if let Some(scope_str) = scope_param.as_deref() {
        auth_url.push_str(&format!("&scope={}", urlencoding::encode(scope_str)));
    }

    if let Some(ref verifier) = code_verifier {
        let challenge = oauth_flow::generate_code_challenge(verifier);
        auth_url.push_str(&format!(
            "&code_challenge={}&code_challenge_method=S256",
            urlencoding::encode(&challenge)
        ));
    }

    // Append provider-specific extra auth params (blocklist enforced)
    if let Some(ref extra) = provider.extra_auth_params {
        const BLOCKLIST: &[&str] = &[
            "client_id",
            "client_secret",
            "redirect_uri",
            "response_type",
            "state",
            "code",
            "code_challenge",
            "code_challenge_method",
            "scope",
            "grant_type",
            "nonce",
        ];
        for (key, value) in extra {
            if oauth_flow::effective_oauth_resource(&provider).is_some() && key == "resource" {
                continue;
            }
            if !BLOCKLIST.contains(&key.as_str()) && key != cid_param {
                auth_url.push_str(&format!(
                    "&{}={}",
                    urlencoding::encode(key),
                    urlencoding::encode(value)
                ));
            }
        }
    }

    if let Some(resource) = oauth_flow::effective_oauth_resource(&provider) {
        auth_url.push_str(&format!("&resource={}", urlencoding::encode(resource)));
    }

    if let Some(nonce) = authorization_nonce {
        auth_url.push_str(&format!("&nonce={nonce}"));
    }

    tracing::info!(
        user_id = %user_id,
        provider_id = %provider_id,
        on_behalf_of = ?on_behalf_of,
        "OAuth connect flow initiated"
    );

    Ok(OAuthInitiateResult {
        authorization_url: auth_url,
        attempt_nonce,
        state_id,
        launch_proof,
    })
}

/// Result from requesting a device code (RFC 8628 step 1).
pub struct DeviceCodeInitiateResult {
    pub user_code: String,
    pub verification_uri: String,
    pub state: String,
    pub expires_in: i64,
    pub interval: i32,
}

/// Result from polling device code status (RFC 8628 step 3).
pub struct DeviceCodePollResult {
    pub status: String,
    pub interval: Option<i32>,
    pub effective_user_id: Option<String>,
}

/// Step 1: Request a device code from the provider.
///
/// Calls the provider's device_code_url to get a device_auth_id + user_code,
/// stores the encrypted identifiers in an oauth_state, and returns the
/// user_code and verification_uri for the frontend to display.
///
/// When `on_behalf_of` is `Some(sa_id)`, the resulting tokens will be stored
/// under the SA's ID instead of the initiating user.
///
/// `additional_scopes` are merged on top of `provider.default_scopes` and sent
/// in the RFC 8628 device code request. Pass an empty slice to preserve the
/// original default-scopes-only behavior.
///
/// `connection_id` (multi-connection rollout): when `Some`, the eventual
/// poll-completion will write the resulting token directly to the
/// `UserApiKey` row carrying this `connection_id` (bypassing
/// `user_provider_tokens`). When `None`, the completion takes the legacy
/// single-tenant path (writing to `user_provider_tokens` keyed by
/// `(user_id, provider_config_id)`). Mirrors the `connection_id`
/// semantics of [`initiate_oauth_connect`].
#[allow(clippy::too_many_arguments)]
pub async fn request_device_code(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    provider_id: &str,
    on_behalf_of: Option<&str>,
    additional_scopes: &[String],
    scope_override: Option<&[String]>,
    connection_id: Option<&str>,
) -> AppResult<DeviceCodeInitiateResult> {
    request_device_code_with_audit(
        db,
        encryption_keys,
        user_id,
        provider_id,
        on_behalf_of,
        additional_scopes,
        scope_override,
        connection_id,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn request_device_code_with_audit(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    provider_id: &str,
    on_behalf_of: Option<&str>,
    additional_scopes: &[String],
    scope_override: Option<&[String]>,
    connection_id: Option<&str>,
    audit: Option<&SecurityEffectIntent>,
) -> AppResult<DeviceCodeInitiateResult> {
    let provider = db
        .collection::<ProviderConfig>(PROVIDER_CONFIGS)
        .find_one(doc! { "_id": provider_id, "is_active": true })
        .await?
        .ok_or_else(|| AppError::NotFound("Provider not found or inactive".to_string()))?;

    if provider.provider_type != "device_code"
        || provider.token_endpoint_auth_method == "private_key_jwt"
        || provider.apex_profile.is_some()
    {
        return Err(AppError::BadRequest(
            "This provider does not use the device code flow".to_string(),
        ));
    }

    ensure_additional_scopes_supported(&provider, additional_scopes)?;
    if let Some(ov) = scope_override {
        ensure_additional_scopes_supported(&provider, ov)?;
    }

    let device_code_url = provider.device_code_url.as_ref().ok_or_else(|| {
        AppError::Internal("Device code provider missing device_code_url".to_string())
    })?;

    // Multi-connection: same precedence as `initiate_oauth_connect`. Codex
    // (the only `device_code` provider today) is provider-owned, so the
    // BYO path won't actually fire, but the branch is here so a future
    // BYO `device_code` provider works without a second patch.
    let resolved = if let Some(conn_id) = connection_id
        && let Some(conn_creds) = user_credentials_service::resolve_connection_oauth_credentials(
            db,
            encryption_keys,
            conn_id,
        )
        .await?
    {
        conn_creds
    } else {
        user_credentials_service::resolve_oauth_credentials(db, encryption_keys, &provider, user_id)
            .await?
    };
    let client_id = resolved.client_id;

    // Branch on device_code_format: "openai" uses JSON, "rfc8628" uses form-urlencoded
    let response = if provider.device_code_format == "openai" {
        // OpenAI's device code endpoint does not accept a `scope` field
        // (scopes are baked into the client registration, e.g. Codex). We
        // enforce this by rejecting `additional_scopes` for openai-format
        // providers above, so the request body here is unchanged from the
        // pre-scope-feature implementation.
        let body = crate::crypto::secret_json::SecretJson(serde_json::Value::Object(
            serde_json::Map::from_iter([(
                oauth_flow::client_id_param_name(&provider).to_string(),
                serde_json::Value::String(client_id.to_string()),
            )]),
        ));
        oauth_flow::expect_json_response(oauth_flow::token_exchange_client().post(device_code_url))
            .json(&body)
            .send()
            .await
            .map_err(|_| AppError::Internal("Device code request failed".into()))?
    } else {
        // RFC 8628: form-urlencoded with client_id and optional scope.
        //
        // Backward-compat: when there are no user-supplied additional scopes
        // we take the exact pre-feature code path so the request body is
        // byte-identical (an admin-seeded provider with empty default_scopes
        // still skips the `scope` form field, matching the old behavior).
        let mut params = zeroize::Zeroizing::new(vec![oauth_flow::client_id_form_field(
            &provider, &client_id,
        )]);
        // Scope resolution shared with `initiate_oauth_connect` (NyxID#917).
        if provider.supports_oauth_scopes
            && let Some(scope_str) = resolve_scope_param(
                provider.default_scopes.as_ref(),
                additional_scopes,
                scope_override,
            )
        {
            params.push(("scope".to_string(), scope_str));
        }
        oauth_flow::expect_json_response(oauth_flow::token_exchange_client().post(device_code_url))
            .form(&params)
            .send()
            .await
            .map_err(|_| AppError::Internal("Device code request failed".into()))?
    };

    if !response.status().is_success() {
        let status = response.status();
        let resp_body = response
            .text()
            .await
            .unwrap_or_else(|_| "unknown".to_string());
        tracing::error!(
            provider_id = %provider_id,
            status = %status,
            "Device code request returned error"
        );
        return Err(AppError::Internal(format!(
            "Device code request failed (HTTP {}, {})",
            status.as_u16(),
            super::provider_diagnostics::response_code(&resp_body)
        )));
    }

    let data: crate::crypto::secret_json::SecretJson = response
        .json()
        .await
        .map_err(|_| AppError::Internal("Failed to parse device code response".into()))?;

    // OpenAI returns `device_auth_id`; standard RFC 8628 returns `device_code`
    let device_auth_id = data["device_auth_id"]
        .as_str()
        .or_else(|| data["device_code"].as_str())
        .ok_or_else(|| {
            AppError::Internal("Missing device_auth_id/device_code in response".to_string())
        })?;

    let user_code = data["user_code"]
        .as_str()
        .or_else(|| data["usercode"].as_str())
        .ok_or_else(|| AppError::Internal("Missing user_code in response".to_string()))?;

    // Verification URI: try response first, then provider config
    let verification_uri = data["verification_uri"]
        .as_str()
        .or_else(|| data["verification_url"].as_str())
        .map(String::from)
        .or_else(|| provider.device_verification_url.clone())
        .ok_or_else(|| {
            AppError::Internal("No verification URI in response or provider config".to_string())
        })?;

    // OpenAI returns interval as a string; handle both string and number
    let interval = data["interval"]
        .as_i64()
        .or_else(|| data["interval"].as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(5) as i32;

    // OpenAI returns expires_at (ISO timestamp); fall back to expires_in (seconds)
    let expires_in = if let Some(expires_at_str) = data["expires_at"].as_str() {
        chrono::DateTime::parse_from_rfc3339(expires_at_str)
            .map(|dt| (dt.timestamp() - Utc::now().timestamp()).max(60))
            .unwrap_or(900)
    } else {
        data["expires_in"].as_i64().unwrap_or(900)
    };

    // Create state document
    let state_id = Uuid::new_v4().to_string();
    let now = Utc::now();
    let expires_at = now + Duration::seconds(expires_in);

    let mut oauth_state = OAuthState {
        apex_issuing_app: None,
        apex_revision: None,
        launch_proof_hash: None,
        pending_callback: None,
        history_context: crate::services::service_history::context::current(),
        id: state_id.clone(),
        user_id: user_id.to_string(),
        provider_config_id: provider_id.to_string(),
        code_verifier: None,
        device_code_encrypted: None,
        user_code_encrypted: None,
        poll_interval: Some(interval),
        last_polled_at: None,
        target_user_id: on_behalf_of.map(String::from),
        credential_user_id: resolved.credential_user_id.clone(),
        redirect_path: None,
        app_return_uri: None,
        flow_kind: None,
        attempt_nonce: None,
        connection_id: connection_id.map(String::from),
        connect_link_id: None,
        authorization_nonce: None,
        consumed: false,
        expires_at,
        created_at: now,
    };

    oauth_state.device_code_encrypted = Some(
        super::oauth_state_record_service::encrypt(
            encryption_keys,
            &oauth_state,
            "device_code_encrypted",
            device_auth_id.as_bytes(),
        )
        .await?,
    );
    oauth_state.user_code_encrypted = Some(
        super::oauth_state_record_service::encrypt(
            encryption_keys,
            &oauth_state,
            "user_code_encrypted",
            user_code.as_bytes(),
        )
        .await?,
    );

    insert_oauth_state(db, &oauth_state, on_behalf_of.unwrap_or(user_id), audit).await?;

    tracing::info!(
        user_id = %user_id,
        provider_id = %provider_id,
        on_behalf_of = ?on_behalf_of,
        "Device code flow initiated"
    );

    Ok(DeviceCodeInitiateResult {
        user_code: user_code.to_string(),
        verification_uri,
        state: state_id,
        expires_in,
        interval,
    })
}

/// Step 3: Poll the provider's device token endpoint.
///
/// OpenAI-style: sends device_auth_id + user_code as JSON, checks HTTP status.
/// On 403/404 = still pending, on 2xx = success with authorization_code + PKCE,
/// then exchanges authorization_code at token_url for actual tokens.
pub async fn poll_device_code(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    provider_id: &str,
    state: &str,
) -> AppResult<DeviceCodePollResult> {
    poll_device_code_with_audit(db, encryption_keys, user_id, provider_id, state, None).await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn poll_device_code_with_audit(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    provider_id: &str,
    state: &str,
    admin_audit: Option<(&str, &SecurityEffectIntent)>,
) -> AppResult<DeviceCodePollResult> {
    let now = Utc::now();

    // Look up state without deleting (we need it for multiple polls)
    let oauth_state = db
        .collection::<OAuthState>(OAUTH_STATES)
        .find_one(doc! { "_id": state })
        .await?
        .ok_or_else(|| AppError::BadRequest("Invalid or expired device code state".to_string()))?;

    // Check the URL account before even expiry cleanup or the polling claim.
    if let Some((target, _)) = admin_audit
        && oauth_state.target_user_id.as_deref() != Some(target)
    {
        return Err(AppError::BadRequest(
            "Device code state service account mismatch".into(),
        ));
    }
    let audit = admin_audit.map(|(_, audit)| audit);

    if oauth_state.expires_at < now {
        db.collection::<OAuthState>(OAUTH_STATES)
            .delete_one(doc! { "_id": state })
            .await?;
        return Ok(DeviceCodePollResult {
            status: "expired".to_string(),
            interval: None,
            effective_user_id: None,
        });
    }

    if oauth_state.provider_config_id != provider_id {
        return Err(AppError::BadRequest(
            "Device code state provider mismatch".to_string(),
        ));
    }

    if oauth_state.user_id != user_id {
        return Err(AppError::BadRequest(
            "Device code state user mismatch".to_string(),
        ));
    }

    let interval_secs = i64::from(oauth_state.poll_interval.unwrap_or(5).max(1));
    let poll_cutoff = now - Duration::seconds(interval_secs);
    let claimed = db
        .collection::<OAuthState>(OAUTH_STATES)
        .find_one_and_update(
            doc! {
                "_id": state,
                "$or": [
                    { "last_polled_at": null },
                    { "last_polled_at": { "$lte": bson::DateTime::from_chrono(poll_cutoff) } },
                ],
            },
            doc! { "$set": { "last_polled_at": bson::DateTime::from_chrono(now) } },
        )
        .await?;
    if claimed.is_none() {
        return Ok(DeviceCodePollResult {
            status: "pending".to_string(),
            interval: oauth_state.poll_interval,
            effective_user_id: None,
        });
    }

    // When admin-on-behalf flow, store tokens under the target SA's ID
    if let Some(context) = oauth_state.history_context.clone() {
        crate::services::service_history::context::replace(context);
    }
    let effective_user_id = oauth_state.target_user_id.as_deref().unwrap_or(user_id);
    let lifecycle_owner = super::erasure_admission::credential_owner(db, effective_user_id).await?;

    // Decrypt device_auth_id
    let device_code_hex = oauth_state
        .device_code_encrypted
        .as_ref()
        .ok_or_else(|| AppError::Internal("OAuth state missing device_auth_id".to_string()))?;
    let device_auth_id = super::oauth_state_record_service::decrypt(
        encryption_keys,
        &oauth_state,
        "device_code_encrypted",
        device_code_hex,
    )
    .await?;

    // Decrypt user_code
    let user_code_hex = oauth_state
        .user_code_encrypted
        .as_ref()
        .ok_or_else(|| AppError::Internal("OAuth state missing user_code".to_string()))?;
    let user_code = super::oauth_state_record_service::decrypt(
        encryption_keys,
        &oauth_state,
        "user_code_encrypted",
        user_code_hex,
    )
    .await?;

    // Load provider config
    let provider = db
        .collection::<ProviderConfig>(PROVIDER_CONFIGS)
        .find_one(doc! { "_id": provider_id, "is_active": true })
        .await?
        .ok_or_else(|| AppError::NotFound("Provider not found".to_string()))?;

    if provider.token_endpoint_auth_method == "private_key_jwt" || provider.apex_profile.is_some() {
        return Err(AppError::BadRequest(
            "Signed APEX clients do not support device-code grants".into(),
        ));
    }
    let device_token_url = provider.device_token_url.as_ref().ok_or_else(|| {
        AppError::Internal("Device code provider missing device_token_url".to_string())
    })?;

    // Multi-connection: when the device-code flow was initiated against a
    // connection (`OAuthState.connection_id`), poll-time client credentials
    // come from THAT connection's `UserApiKey` rather than the
    // single-row `user_provider_credentials` table. Falls back to the
    // legacy resolution (credential_user_id-keyed) for connection-less
    // flows.
    let resolved = if let Some(conn_id) = oauth_state.connection_id.as_deref()
        && let Some(conn_creds) = user_credentials_service::resolve_connection_oauth_credentials(
            db,
            encryption_keys,
            conn_id,
        )
        .await?
    {
        conn_creds
    } else {
        user_credentials_service::resolve_token_oauth_credentials(
            db,
            encryption_keys,
            &provider,
            oauth_state.credential_user_id.as_deref(),
        )
        .await?
    };
    let poll_client_id = &resolved.client_id;
    let attempt = super::personal_erasure_service::issuance::begin(
        db,
        &lifecycle_owner,
        effective_user_id,
        state,
        provider_id,
    )
    .await?;

    // Branch on device_code_format
    let is_openai = provider.device_code_format == "openai";

    let response = if is_openai {
        // OpenAI-style poll: send device_auth_id + user_code as JSON
        let poll_body = crate::crypto::secret_json::SecretJson(serde_json::json!({
            "device_auth_id": device_auth_id.as_str(),
            "user_code": user_code.as_str(),
        }));
        oauth_flow::expect_json_response(oauth_flow::token_exchange_client().post(device_token_url))
            .json(&poll_body)
            .send()
            .await
            .map_err(|_| AppError::Internal("Device code poll failed".into()))?
    } else {
        // RFC 8628: form-urlencoded with grant_type, device_code, client_id
        let mut params = zeroize::Zeroizing::new(vec![
            (
                "grant_type".to_string(),
                "urn:ietf:params:oauth:grant-type:device_code".to_string(),
            ),
            ("device_code".to_string(), device_auth_id.to_string()),
        ]);
        params.push(oauth_flow::client_id_form_field(&provider, poll_client_id));
        oauth_flow::expect_json_response(oauth_flow::token_exchange_client().post(device_token_url))
            .form(&params)
            .send()
            .await
            .map_err(|_| AppError::Internal("Device code poll failed".into()))?
    };

    let status_code = response.status();
    let raw_body = Zeroizing::new(
        response
            .text()
            .await
            .map_err(|_| AppError::Internal("Device poll response could not be read".into()))?,
    );
    super::personal_erasure_service::issuance::observe_body(
        db,
        encryption_keys,
        &attempt,
        &lifecycle_owner,
        &provider,
        &resolved,
        &raw_body,
    )
    .await?;

    // OpenAI: 403/404 = authorization pending
    if is_openai
        && (status_code == reqwest::StatusCode::FORBIDDEN
            || status_code == reqwest::StatusCode::NOT_FOUND)
    {
        super::personal_erasure_service::issuance::settled(db, &attempt, false).await?;
        return Ok(DeviceCodePollResult {
            status: "pending".to_string(),
            interval: oauth_state.poll_interval,
            effective_user_id: None,
        });
    }

    if !status_code.is_success() {
        match classify_device_poll_failure(status_code, &raw_body) {
            Ok(DevicePollFlow::Pending) => {
                super::personal_erasure_service::issuance::settled(db, &attempt, false).await?;
                return Ok(DeviceCodePollResult {
                    status: "pending".to_string(),
                    interval: oauth_state.poll_interval,
                    effective_user_id: None,
                });
            }
            Ok(DevicePollFlow::SlowDown) => {
                let new_interval = oauth_state.poll_interval.unwrap_or(5) + 5;
                db.collection::<OAuthState>(OAUTH_STATES)
                    .update_one(
                        doc! { "_id": state },
                        doc! { "$set": { "poll_interval": new_interval } },
                    )
                    .await?;
                super::personal_erasure_service::issuance::settled(db, &attempt, false).await?;
                return Ok(DeviceCodePollResult {
                    status: "slow_down".to_string(),
                    interval: Some(new_interval),
                    effective_user_id: None,
                });
            }
            Ok(DevicePollFlow::Expired) => {
                db.collection::<OAuthState>(OAUTH_STATES)
                    .delete_one(doc! { "_id": state })
                    .await?;
                super::personal_erasure_service::issuance::settled(db, &attempt, false).await?;
                return Ok(DeviceCodePollResult {
                    status: "expired".to_string(),
                    interval: None,
                    effective_user_id: None,
                });
            }
            Ok(DevicePollFlow::Denied) => {
                db.collection::<OAuthState>(OAUTH_STATES)
                    .delete_one(doc! { "_id": state })
                    .await?;
                super::personal_erasure_service::issuance::settled(db, &attempt, false).await?;
                return Ok(DeviceCodePollResult {
                    status: "denied".to_string(),
                    interval: None,
                    effective_user_id: None,
                });
            }
            Err(err) => {
                tracing::error!(
                    provider_id = %provider_id,
                    status = %status_code,
                    provider_code = super::provider_diagnostics::response_code(&raw_body),
                    "Device code poll failed with provider error"
                );
                return Err(err);
            }
        }
    }

    // Success (2xx): parse response
    let resp_data: crate::crypto::secret_json::SecretJson = serde_json::from_str(&raw_body)
        .map_err(|_| AppError::Internal("Failed to parse poll response".into()))?;
    let resp_data = &resp_data.0;

    // OpenAI returns authorization_code + PKCE for a second exchange step
    if let Some(authorization_code) = resp_data["authorization_code"].as_str() {
        let code_verifier = resp_data["code_verifier"].as_str().ok_or_else(|| {
            AppError::Internal("Missing code_verifier in device poll response".to_string())
        })?;

        let token_url = provider.token_url.as_ref().ok_or_else(|| {
            AppError::Internal("Provider missing token_url for code exchange".to_string())
        })?;

        // Exchange authorization_code at token_url with PKCE
        // Codex CLI uses form-urlencoded (NOT JSON) and redirect_uri = {issuer}/deviceauth/callback
        let issuer = device_token_url
            .find("/api/accounts/")
            .map(|idx| &device_token_url[..idx])
            .unwrap_or("https://auth.openai.com");
        let redirect_uri = format!("{issuer}/deviceauth/callback");

        let mut token_params = Zeroizing::new(vec![
            ("grant_type".to_string(), "authorization_code".to_string()),
            ("code".to_string(), authorization_code.to_string()),
            ("redirect_uri".to_string(), redirect_uri),
            ("code_verifier".to_string(), code_verifier.to_string()),
        ]);
        token_params.push(oauth_flow::client_id_form_field(&provider, poll_client_id));

        let token_response =
            oauth_flow::expect_json_response(oauth_flow::token_exchange_client().post(token_url))
                .form(&token_params)
                .send()
                .await
                .map_err(|_| AppError::Internal("Device code token exchange failed".into()))?;

        let status = token_response.status();
        let raw_body = Zeroizing::new(token_response.text().await.map_err(|_| {
            AppError::Internal("Device code token response could not be read".into())
        })?);

        super::personal_erasure_service::issuance::observe_body(
            db,
            encryption_keys,
            &attempt,
            &lifecycle_owner,
            &provider,
            &resolved,
            &raw_body,
        )
        .await?;

        let token_data = match parse_token_exchange_response(status, &raw_body) {
            Ok(value) => value,
            Err(err) => {
                tracing::error!(
                    provider_id = %provider_id,
                    status = %status,
                    provider_code = super::provider_diagnostics::response_code(&raw_body),
                    "Device code token exchange returned error"
                );
                return Err(err);
            }
        };

        return store_device_code_tokens(
            db,
            encryption_keys,
            effective_user_id,
            provider_id,
            state,
            resolved.credential_user_id.as_deref(),
            oauth_state.connection_id.as_deref(),
            &token_data,
            now,
            resolved.app_source,
            &lifecycle_owner,
            &provider,
            &resolved,
            &attempt,
            audit,
        )
        .await;
    }

    // Standard flow: access_token directly in poll response
    store_device_code_tokens(
        db,
        encryption_keys,
        effective_user_id,
        provider_id,
        state,
        oauth_state.credential_user_id.as_deref(),
        oauth_state.connection_id.as_deref(),
        resp_data,
        now,
        resolved.app_source,
        &lifecycle_owner,
        &provider,
        &resolved,
        &attempt,
        audit,
    )
    .await
}

/// Store tokens from a device code flow response (either direct or after code exchange).
///
/// `connection_id` (multi-connection rollout): when `Some`, the tokens
/// are written directly to the matching `UserApiKey` row (via
/// [`user_api_key_service::write_oauth_tokens_to_key`]), bypassing
/// `user_provider_tokens`. When `None`, the legacy single-tenant path
/// runs (`delete_many` + `insert_one` on `user_provider_tokens`).
#[allow(clippy::too_many_arguments)]
async fn store_device_code_tokens(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    provider_id: &str,
    state: &str,
    credential_user_id: Option<&str>,
    connection_id: Option<&str>,
    token_data: &serde_json::Value,
    now: chrono::DateTime<Utc>,
    app_source: super::oauth_app_source::OAuthAppSource,
    lifecycle_owner: &str,
    provider: &ProviderConfig,
    credentials: &user_credentials_service::ResolvedOAuthCredentials,
    attempt: &str,
    audit: Option<&SecurityEffectIntent>,
) -> AppResult<DeviceCodePollResult> {
    super::personal_erasure_service::issuance::received(
        db,
        encryption_keys,
        attempt,
        lifecycle_owner,
        provider,
        credentials,
        crate::services::personal_erasure_service::issuance::IssuedTokens {
            access: token_data["access_token"].as_str(),
            refresh: token_data["refresh_token"].as_str(),
        },
    )
    .await?;
    let result = publish_device_code_tokens(
        db,
        encryption_keys,
        user_id,
        provider_id,
        state,
        credential_user_id,
        connection_id,
        token_data,
        now,
        app_source,
        lifecycle_owner,
        attempt,
        audit,
    )
    .await;

    if result.is_ok() {
        super::personal_erasure_service::issuance::settled(db, attempt, true).await?;
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn publish_device_code_tokens(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    provider_id: &str,
    state: &str,
    credential_user_id: Option<&str>,
    connection_id: Option<&str>,
    token_data: &serde_json::Value,
    now: chrono::DateTime<Utc>,
    app_source: super::oauth_app_source::OAuthAppSource,
    lifecycle_owner: &str,
    attempt: &str,
    audit: Option<&SecurityEffectIntent>,
) -> AppResult<DeviceCodePollResult> {
    let access_token = token_data["access_token"]
        .as_str()
        .ok_or_else(|| AppError::Internal("Missing access_token in token response".to_string()))?;

    let refresh_token = token_data["refresh_token"].as_str();
    let expires_in = token_data["expires_in"].as_i64();
    let scope = token_data["scope"].as_str();

    let token_expires_at = expires_in.map(|secs| now + Duration::seconds(secs));

    // Multi-connection path: write tokens directly to the UserApiKey
    // identified by connection_id, then delete the OAuth state. State
    // deletion happens AFTER the token write so reconcile's "no live
    // state ⇒ abandoned" inference can never observe an in-flight
    // window where the new credential isn't yet visible (issue #653
    // race fix parity with `handle_oauth_callback`).
    if let Some(ref conn_id) = connection_id {
        super::personal_erasure_service::issuance::installing(attempt, crate::services::user_api_key_service::write_oauth_tokens_to_key(
            db,
            encryption_keys,
            conn_id,
            access_token,
            refresh_token,
            scope,
            token_expires_at,
            Some(app_source),
        ))
        .await
        .inspect_err(|e| {
            tracing::warn!(
                user_id = %user_id,
                provider_id = %provider_id,
                connection_id = %conn_id,
                error = %e,
                "multi-connection device-code write failed; OAuthState left in place (TTL will sweep)"
            );
        })?;

        let _ = db
            .collection::<OAuthState>(OAUTH_STATES)
            .delete_one(doc! { "_id": state })
            .await;

        tracing::info!(
            user_id = %user_id,
            provider_id = %provider_id,
            connection_id = %conn_id,
            "Device code tokens written to UserApiKey (multi-connection path)"
        );

        return Ok(DeviceCodePollResult {
            status: "complete".to_string(),
            interval: None,
            effective_user_id: Some(user_id.to_string()),
        });
    }

    // ── Legacy single-tenant path ──
    // Preserve the authorization lineage across reconnect replacement so an
    // older assistant evidence snapshot cannot target the new token.
    let existing_token = db
        .collection::<UserProviderToken>(COLLECTION_NAME)
        .find_one(doc! {
            "user_id": user_id,
            "provider_config_id": provider_id,
        })
        .sort(doc! { "updated_at": -1_i32 })
        .await?;
    let state_version = next_provider_token_state_version(existing_token.as_ref())?;

    let id = existing_token
        .as_ref()
        .map(|old| old.id.clone())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let (versions, access_enc, refresh_enc) = super::credential_record_service::oauth_token_fields(
        encryption_keys,
        &id,
        user_id,
        existing_token.as_ref(),
        access_token,
        refresh_token,
    )
    .await?;
    let token = UserProviderToken {
        secret_context_versions: versions,
        id,
        user_id: user_id.to_string(),
        provider_config_id: provider_id.to_string(),
        connection_id: None,
        credential_user_id: credential_user_id.map(String::from),
        token_type: "oauth2".to_string(),
        access_token_encrypted: Some(access_enc),
        refresh_token_encrypted: refresh_enc,
        token_scopes: scope.map(String::from),
        expires_at: token_expires_at,
        api_key_encrypted: None,
        status: "active".to_string(),
        state_version,
        last_refreshed_at: None,
        last_used_at: None,
        error_message: None,
        label: None,
        metadata: None,
        gateway_url: None,
        created_at: now,
        updated_at: now,
    };

    commit_legacy_authorization(
        db,
        LegacyAuthorization {
            token: &token,
            expected: existing_token.as_ref(),
            lifecycle_owner,
            state,
            attempt,
            audit,
            tokens: crate::services::personal_erasure_service::issuance::IssuedTokens {
                access: Some(access_token),
                refresh: refresh_token,
            },
        },
    )
    .await?;

    tracing::info!(
        user_id = %user_id,
        provider_id = %provider_id,
        "Device code OAuth token stored"
    );

    Ok(DeviceCodePollResult {
        status: "complete".to_string(),
        interval: None,
        effective_user_id: Some(user_id.to_string()),
    })
}

struct LegacyAuthorization<'a> {
    token: &'a UserProviderToken,
    expected: Option<&'a UserProviderToken>,
    lifecycle_owner: &'a str,
    state: &'a str,
    attempt: &'a str,
    tokens: super::personal_erasure_service::issuance::IssuedTokens<'a>,
    audit: Option<&'a SecurityEffectIntent>,
}

/// Commit legacy reconnects under their stable record identity. Source-state
/// comparison, owner erasure fencing and state consumption are one majority
/// transaction, so a held callback cannot insert a successor after a sweep.
async fn commit_legacy_authorization(
    db: &mongodb::Database,
    authorization: LegacyAuthorization<'_>,
) -> AppResult<()> {
    let mut tx = db.client().start_session().await?;
    tx.start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .write_concern(mongodb::options::WriteConcern::majority())
        .await?;
    let result = commit_legacy_authorization_in_session(db, authorization, &mut tx).await;
    super::org_membership_authority::finish(tx, result).await
}

async fn commit_legacy_authorization_in_session(
    db: &mongodb::Database,
    authorization: LegacyAuthorization<'_>,
    tx: &mut mongodb::ClientSession,
) -> AppResult<()> {
    let LegacyAuthorization {
        token,
        expected,
        lifecycle_owner,
        state,
        attempt,
        tokens,
        audit,
    } = authorization;
    let super::personal_erasure_service::issuance::IssuedTokens { access, refresh } = tokens;

    super::erasure_admission::fence_credential_target_in_session(
        db,
        &token.user_id,
        lifecycle_owner,
        &mut *tx,
    )
    .await?;
    let current = db
        .collection::<UserProviderToken>(COLLECTION_NAME)
        .find_one(doc! {"user_id":&token.user_id,"provider_config_id":&token.provider_config_id})
        .sort(doc! {"updated_at":-1})
        .session(&mut *tx)
        .await?;
    let same = match (&current, expected) {
        (None, None) => true,
        (Some(live), Some(old)) => {
            live.id == old.id
                && live.user_id == old.user_id
                && live.provider_config_id == old.provider_config_id
                && live.state_version == old.state_version
                && live.secret_context_versions == old.secret_context_versions
                && live.access_token_encrypted == old.access_token_encrypted
                && live.refresh_token_encrypted == old.refresh_token_encrypted
                && live.api_key_encrypted == old.api_key_encrypted
                && live.credential_user_id == old.credential_user_id
        }
        _ => false,
    };
    if !same {
        return Err(AppError::Conflict(
            "Provider authorization changed while this exchange was held".into(),
        ));
    }
    let modified = if current.is_some() {
        let changed = db
            .collection::<UserProviderToken>(COLLECTION_NAME)
            .replace_one(doc! {"_id":&token.id,"user_id":&token.user_id}, token)
            .session(&mut *tx)
            .await?;
        if changed.matched_count != 1 {
            return Err(AppError::Conflict("Provider credential changed".into()));
        }
        changed.modified_count == 1
    } else {
        db.collection::<UserProviderToken>(COLLECTION_NAME)
            .insert_one(token)
            .session(&mut *tx)
            .await?;
        true
    };
    super::personal_erasure_service::issuance::installed_in_session(
        db,
        attempt,
        crate::services::personal_erasure_service::issuance::InstallationTarget {
            owner: &token.user_id,
            provider: &token.provider_config_id,
            collection: COLLECTION_NAME,
            record_id: &token.id,
        },
        super::personal_erasure_service::issuance::installation_tokens(access, refresh)?,
        &mut *tx,
    )
    .await?;
    let consumed = db
        .collection::<OAuthState>(OAUTH_STATES)
        .delete_one(doc! {"_id":state,"provider_config_id":&token.provider_config_id})
        .session(&mut *tx)
        .await?;
    if consumed.deleted_count != 1 {
        return Err(AppError::Conflict(
            "OAuth authorization state changed".into(),
        ));
    }
    if modified && let Some(audit) = audit {
        super::security_effect_service::enqueue_in_session(
            db,
            &mut *tx,
            std::slice::from_ref(audit),
        )
        .await?;
    }
    Ok(())
}

/// Peek at an OAuth state without consuming it (for the generic callback handler).
pub async fn peek_oauth_state(db: &mongodb::Database, state_id: &str) -> AppResult<OAuthState> {
    db.collection::<OAuthState>(OAUTH_STATES)
        .find_one(doc! { "_id": state_id })
        .await?
        .ok_or_else(|| AppError::BadRequest("Invalid or expired OAuth state".to_string()))
}

/// Handle the OAuth2 callback after user authorizes.
///
/// Uses a dedicated no-redirect HTTP client (SEC-H2) for the token exchange.
///
/// Returns an [`OAuthCallbackOutcome`]. Two write paths are possible:
///
/// - **Multi-connection** (`OAuthState.connection_id.is_some()`): tokens
///   are written directly to the matching `UserApiKey` row via
///   [`user_api_key_service::write_oauth_tokens_to_key`]. The
///   `user_provider_tokens` collection is **not** touched. The outcome
///   carries `connection_id: Some(...)` so the caller can skip the
///   legacy fan-out sync.
///
/// - **Legacy** (`connection_id.is_none()`): existing behavior —
///   `delete_many({user, provider})` followed by `insert_one(new token)`
///   on `user_provider_tokens`. The outcome carries
///   `connection_id: None` and the caller typically follows with
///   `sync_provider_token_to_api_keys` to fan tokens out to legacy keys.
#[cfg(test)]
pub async fn handle_oauth_callback(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    base_url: &str,
    provider_id: &str,
    code: &str,
    state: &str,
) -> AppResult<OAuthCallbackOutcome> {
    // Atomic-claim the state: flip `consumed` from false→true, returning
    // the document. A concurrent callback (replay) loses the race because
    // the filter requires `consumed: { $ne: true }`.
    //
    // Critically, we do NOT delete the state here (as the previous
    // implementation did). Deleting up-front opened a race window
    // [state-deleted, token-inserted] of ~1+s during which
    // `reconcile_pending_oauth_placeholder`'s "no live OAuth state ⇒
    // abandoned ⇒ fail placeholder" inference would prematurely mark the
    // pending placeholder as `failed` for an in-flight successful OAuth
    // (issue #653 race regression caught in PR #723 review). Keeping the
    // row alive (with `consumed=true`) closes that window. The state is
    // deleted at the end of this function, after the new token is in.
    let now = Utc::now();
    let oauth_state = db
        .collection::<OAuthState>(OAUTH_STATES)
        .find_one_and_update(
            doc! { "_id": state, "consumed": { "$ne": true } },
            doc! { "$set": { "consumed": true } },
        )
        .await?
        .ok_or_else(|| AppError::BadRequest("Invalid or expired OAuth state".to_string()))?;

    if oauth_state.expires_at < now {
        // Best-effort cleanup of the just-claimed-but-expired state so it
        // doesn't sit in the collection until natural expiry sweeps.
        let _ = db
            .collection::<OAuthState>(OAUTH_STATES)
            .delete_one(doc! { "_id": state })
            .await;
        return Err(AppError::BadRequest("OAuth state has expired".to_string()));
    }

    if oauth_state.provider_config_id != provider_id {
        return Err(AppError::BadRequest(
            "OAuth state provider mismatch".to_string(),
        ));
    }

    complete_claimed_oauth_callback(db, encryption_keys, base_url, code, &oauth_state).await
}

/// Exchange a provider code after atomically claiming its state. Keep the
/// state row until completion so credential reconciliation sees live work.
pub(crate) async fn complete_claimed_oauth_callback(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    base_url: &str,
    code: &str,
    oauth_state: &OAuthState,
) -> AppResult<OAuthCallbackOutcome> {
    let now = Utc::now();
    let state = oauth_state.id.as_str();
    let provider_id = oauth_state.provider_config_id.as_str();

    // When admin-on-behalf flow, store tokens under the target SA's ID
    if let Some(context) = oauth_state.history_context.clone() {
        crate::services::service_history::context::replace(context);
    }
    let effective_user_id = oauth_state
        .target_user_id
        .as_deref()
        .unwrap_or(&oauth_state.user_id);
    let user_id = effective_user_id;
    let lifecycle_owner = super::erasure_admission::credential_owner(db, user_id).await?;

    // Load provider config
    let provider = db
        .collection::<ProviderConfig>(PROVIDER_CONFIGS)
        .find_one(doc! { "_id": provider_id, "is_active": true })
        .await?
        .ok_or_else(|| AppError::NotFound("Provider not found".to_string()))?;

    ensure_oauth_provider_configured(&provider)?;

    let token_url = provider
        .token_url
        .as_ref()
        .expect("OAuth provider configuration checked above");

    // Reuse the same OAuth client that was selected during initiation.
    //
    // Multi-connection: the initiate path resolved client credentials from
    // the connection's own `UserApiKey` when `connection_id` was set, so
    // the exchange must use the same source — otherwise the authorize
    // URL would have been signed with the Custom App's client_id but the
    // code-exchange would carry whatever (`user_provider_credentials` or
    // `ProviderConfig`) happened to be present, and Lark would reject
    // the exchange with `redirect_uri_mismatch` / `invalid_client`.
    let resolved = if let Some(conn_id) = oauth_state.connection_id.as_deref()
        && let Some(conn_creds) = user_credentials_service::resolve_connection_oauth_credentials(
            db,
            encryption_keys,
            conn_id,
        )
        .await?
    {
        conn_creds
    } else {
        user_credentials_service::resolve_token_oauth_credentials(
            db,
            encryption_keys,
            &provider,
            oauth_state.credential_user_id.as_deref(),
        )
        .await?
    };

    let apex_resource = super::apex_oauth_service::connection_resource(
        db,
        &provider,
        oauth_state.connection_id.as_deref(),
    )
    .await?;
    super::apex_oauth_service::fence_completion(db, &provider, oauth_state, &resolved.client_id)
        .await?;
    // Use the generic callback URL (must match what was sent in initiate)
    let callback_url = format!(
        "{}/api/v1/providers/callback",
        base_url.trim_end_matches('/')
    );

    // Exchange code for tokens
    let params = zeroize::Zeroizing::new(vec![
        ("grant_type".to_string(), "authorization_code".to_string()),
        ("code".to_string(), code.to_string()),
        ("redirect_uri".to_string(), callback_url),
    ]);

    let mut trailing = zeroize::Zeroizing::new(Vec::new());
    if let Some(encrypted_verifier) = oauth_state.code_verifier.as_deref() {
        let verifier = super::oauth_state_record_service::decrypt(
            encryption_keys,
            oauth_state,
            "code_verifier",
            encrypted_verifier,
        )
        .await?;
        trailing.push(("code_verifier".to_string(), verifier.to_string()));
    }

    // SEC-H2: Use no-redirect client for token exchange
    let request = super::oauth_client_auth::token_request_with_trailing_params(
        &provider, &resolved, token_url, &params, &trailing,
    )?;
    let attempt = super::personal_erasure_service::issuance::begin(
        db,
        &lifecycle_owner,
        user_id,
        state,
        provider_id,
    )
    .await?;
    let token_response = request
        .send()
        .await
        .map_err(|_| AppError::Internal("OAuth token exchange failed".into()))?;

    let status = token_response.status();
    // Read the body once as text so we can both (a) parse provider-shaped
    // error envelopes that come back with HTTP 200 (Lark / Feishu return
    // `{"code": <non-zero>, "msg": "..."}` with a 200 status) and (b) keep
    // token payload from this single bounded-lifetime response value.
    let raw_body = Zeroizing::new(
        token_response
            .text()
            .await
            .unwrap_or_else(|_| "unknown".to_string()),
    );

    super::personal_erasure_service::issuance::observe_body(
        db,
        encryption_keys,
        &attempt,
        &lifecycle_owner,
        &provider,
        &resolved,
        &raw_body,
    )
    .await?;

    let token_data = match parse_token_exchange_response(status, &raw_body) {
        Ok(value) => value,
        Err(err) => {
            // Only finite error classification and status enter diagnostics.
            tracing::error!(
                provider_id = %provider_id,
                status = %status,
                provider_code = super::provider_diagnostics::response_code(&raw_body),
                "OAuth token exchange returned error"
            );
            return Err(err);
        }
    };

    let token_payload = oauth_token_payload(&token_data);

    super::personal_erasure_service::issuance::received(
        db,
        encryption_keys,
        &attempt,
        &lifecycle_owner,
        &provider,
        &resolved,
        crate::services::personal_erasure_service::issuance::IssuedTokens {
            access: token_payload["access_token"].as_str(),
            refresh: token_payload["refresh_token"].as_str(),
        },
    )
    .await?;
    let result: AppResult<OAuthCallbackOutcome> = async {
        let access_token = match token_payload["access_token"].as_str() {
            Some(token) => token,
            None => {
                tracing::error!(
                    provider_id = %provider_id,
                    status = %status,
                    provider_code = super::provider_diagnostics::response_code(&raw_body),
                    "OAuth token exchange response missing access_token"
                );
                // Surface a fixed actionable classification without provider text.
                return Err(
                    token_exchange_provider_error(&token_data).unwrap_or_else(|| {
                        AppError::BadRequest(
                            "Identity provider did not return an access token. \
                     Re-check the app credentials and try connecting again."
                                .to_string(),
                        )
                    }),
                );
            }
        };

        let refresh_token = token_payload["refresh_token"].as_str();
        let expires_in = oauth_flow::token_expires_in(&provider, token_payload).or_else(||provider.apex_profile.as_ref().and_then(|p|p.token_lifetime_secs));
        if provider.apex_profile.is_some() && expires_in.is_none_or(|s|s<=0 || s>86400) { return Err(super::apex_oauth_service::reconnect()); }
        let scope = token_payload["scope"].as_str();

        super::apex_oauth_service::validate_scopes(apex_resource.as_ref(),scope)?;
        super::apex_oauth_service::fence_completion(db,&provider,oauth_state,&resolved.client_id).await?;
        let issuing_app = oauth_state.apex_issuing_app.clone();
        let token_expires_at = expires_in.map(|secs| now + Duration::seconds(secs));

        // Branch on connection_id (set by `initiate_oauth_connect` when the
        // flow is part of a fresh multi-connection add). When present, the
        // new tokens land directly on the matching `UserApiKey` row and the
        // `user_provider_tokens` collection is untouched. Otherwise: legacy
        // single-tenant path — delete + insert into `user_provider_tokens`.
        if let Some(ref conn_id) = oauth_state.connection_id {
            // The pre-encrypted blobs computed above are discarded; the
            // helper owns encryption end-to-end (encrypts from plaintext).
            // Letting them drop naturally at end-of-scope is functionally
            // identical to dropping them explicitly.
            if oauth_state.flow_kind.as_deref() == Some(OAuthFlowKind::ChatConnect.as_wire()) {
                let nonce = oauth_state.attempt_nonce.as_deref().ok_or_else(|| {
                    AppError::BadRequest("Invalid chat OAuth attempt".to_string())
                })?;
                let wrote = super::personal_erasure_service::issuance::installing(&attempt, crate::services::user_api_key_service::write_chat_oauth_tokens_to_key_with_issuing_app(
                    db,
                    encryption_keys,
                    conn_id,
                    nonce,
                    access_token,
                    refresh_token,
                    scope,
                    token_expires_at,
                    Some(resolved.app_source),
                issuing_app.as_ref(),
                ))
                .await?;
                if !wrote {
                    return Err(AppError::BadRequest(
                        "OAuth attempt is no longer current".to_string(),
                    ));
                }
            } else {
                super::personal_erasure_service::issuance::installing(&attempt, crate::services::user_api_key_service::write_oauth_tokens_to_key_with_issuing_app(
                db,
                encryption_keys,
                conn_id,
                access_token,
                refresh_token,
                scope,
                token_expires_at,
                Some(resolved.app_source),
                issuing_app.as_ref(),
            ))
            .await
            .inspect_err(|e| {
                // Multi-connection write failed (e.g. UserApiKey was
                // deleted mid-flow). The OAuth state row is still alive
                // with `consumed: true` and will be cleaned up by TTL.
                // Logging here so the rare race is visible to ops without
                // requiring a heavier audit-log emission.
                tracing::warn!(
                    user_id = %user_id,
                    provider_id = %provider_id,
                    connection_id = %conn_id,
                    error = %e,
                    "multi-connection write failed; OAuthState left consumed=true (TTL will sweep)"
                );
            })?;
            }

            // Best-effort cleanup of the consumed OAuth state. Identical
            // ordering to the legacy branch (done last so reconcile's "no
            // live state => abandoned" inference can never observe an
            // in-flight window where the new token isn't yet visible).
            let _ = db
                .collection::<OAuthState>(OAUTH_STATES)
                .delete_one(doc! { "_id": state })
                .await;

            tracing::info!(
                user_id = %user_id,
                provider_id = %provider_id,
                connection_id = %conn_id,
                "OAuth tokens written to UserApiKey (multi-connection callback path)"
            );

            return Ok(OAuthCallbackOutcome {
                user_id: user_id.to_string(),
                provider_config_id: provider_id.to_string(),
                connection_id: Some(conn_id.clone()),
            });
        }

        // ── Legacy single-tenant path ──
        // Upsert: remove existing token for this user+provider, insert new.
        //
        // NyxID#917: before deleting, snapshot the existing token's
        // refresh_token_encrypted and token_scopes. Many providers omit
        // `refresh_token` on subsequent authorization-code exchanges (it was
        // issued once at initial grant) and `scope` is optional in OAuth token
        // responses. Without this preservation, a manage-scopes re-auth on a
        // legacy `connection_id: null` connection would advance
        // `last_authorized_at` (so the wizard reports success) while wiping
        // the central UserProviderToken's refresh token / recorded scopes —
        // making `sync_provider_token_to_api_keys_after_authorization` fan
        // those nulls back out to the legacy UserApiKey rows.
        let existing_token = db
            .collection::<UserProviderToken>(COLLECTION_NAME)
            .find_one(doc! {
                "user_id": user_id,
                "provider_config_id": provider_id,
            })
            .sort(doc! { "updated_at": -1_i32 })
            .await?;
        let state_version = next_provider_token_state_version(existing_token.as_ref())?;

        let id=existing_token.as_ref().map(|old|old.id.clone()).unwrap_or_else(||Uuid::new_v4().to_string());
        let (versions,access_enc,preserved_refresh_enc)=super::credential_record_service::oauth_token_fields(
            encryption_keys,&id,user_id,existing_token.as_ref(),access_token,refresh_token).await?;
        let preserved_scope = scope
            .map(String::from)
            .or_else(|| existing_token.as_ref().and_then(|t| t.token_scopes.clone()));

        let token = UserProviderToken {
            secret_context_versions: versions,
            id,
            user_id: user_id.to_string(),
            provider_config_id: provider_id.to_string(),
            connection_id: None,
            credential_user_id: resolved.credential_user_id.clone(),
            token_type: "oauth2".to_string(),
            access_token_encrypted: Some(access_enc),
            refresh_token_encrypted: preserved_refresh_enc,
            token_scopes: preserved_scope,
            expires_at: token_expires_at,
            api_key_encrypted: None,
            status: "active".to_string(),
            state_version,
            last_refreshed_at: None,
            last_used_at: None,
            error_message: None,
            label: None,
            metadata: None,
            gateway_url: None,
            created_at: now,
            updated_at: now,
        };

        commit_legacy_authorization(db, LegacyAuthorization {
    token: &token, expected: existing_token.as_ref(), lifecycle_owner: &lifecycle_owner, state, attempt: &attempt, audit: None,
    tokens: crate::services::personal_erasure_service::issuance::IssuedTokens {access: Some(access_token), refresh: refresh_token},
})
            .await?;

        // Now that the new token is durable, delete the consumed OAuth state.
        // Best-effort: an error here is harmless since `expires_at` will sweep
        // it later. Done last so reconcile's "no live state ⇒ abandoned"
        // inference can never observe the in-flight window where the new
        // token isn't yet visible (issue #653 race fix).
        let _ = db
            .collection::<OAuthState>(OAUTH_STATES)
            .delete_one(doc! { "_id": state })
            .await;

        tracing::info!(
            user_id = %user_id,
            provider_id = %provider_id,
            "OAuth token stored for provider"
        );

        Ok(OAuthCallbackOutcome {
            user_id: token.user_id,
            provider_config_id: token.provider_config_id,
            connection_id: None,
        })
    }
    .await;
    if result.is_ok() {
        super::personal_erasure_service::issuance::settled(db, &attempt, true).await?;
    }
    result
}

fn oauth_token_payload(token_data: &serde_json::Value) -> &serde_json::Value {
    if token_data
        .get("access_token")
        .and_then(|value| value.as_str())
        .is_some()
    {
        return token_data;
    }
    token_data
        .get("data")
        .filter(|data| {
            data.get("access_token")
                .and_then(|value| value.as_str())
                .is_some()
        })
        .unwrap_or(token_data)
}

/// Map recognized provider failure shapes to a finite safe vocabulary.
/// Provider messages/descriptions and raw bodies can contain credentials.
fn token_exchange_provider_error(token_data: &serde_json::Value) -> Option<AppError> {
    super::provider_diagnostics::rejection(token_data).map(|error| {
        AppError::BadRequest(format!(
            "Identity provider rejected authorization ({}): {}",
            error.code, error.message
        ))
    })
}

/// Parse provider-shaped failures (including Lark HTTP 200) without echoing
/// arbitrary provider fields, malformed JSON values or transport bodies.
fn parse_token_exchange_response(
    status: reqwest::StatusCode,
    raw_body: &str,
) -> AppResult<crate::crypto::secret_json::SecretJson> {
    let parsed: Option<crate::crypto::secret_json::SecretJson> =
        serde_json::from_str(raw_body).ok();

    // A provider-shaped error can appear regardless of HTTP status (Lark
    // returns it with 200). Recognize it before treating the payload as success.
    if let Some(ref value) = parsed
        && let Some(provider_err) = token_exchange_provider_error(value)
    {
        return Err(provider_err);
    }

    if !status.is_success() {
        // Non-2xx with no recognizable provider error envelope. Surface the
        // status (RFC-style "the provider returned an error") without echoing
        // the raw body, which may contain HTML or sensitive transport noise.
        return Err(AppError::BadRequest(format!(
            "Identity provider returned an error during token exchange (HTTP {}). \
             Re-check the app credentials and try connecting again.",
            status.as_u16()
        )));
    }

    // 2xx: retain the zeroizing tree on every success and rejection path.
    parsed.filter(|value| value.is_object()).ok_or_else(|| AppError::BadRequest(
        "Identity provider returned an unreadable token response. Re-check the app credentials and try connecting again.".into()
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevicePollFlow {
    Pending,
    SlowDown,
    Expired,
    Denied,
}

/// Classify a non-2xx device-code poll response body. Returns:
/// - `Ok(DevicePollFlow)` for the four RFC 8628 flow-control states the
///   caller maps to "pending"/"slow_down"/"expired"/"denied",
/// - `Err(AppError::BadRequest)` for any other recognizable provider error
///   (RFC 6749 / Lark envelope) or an opaque non-2xx. The error carries only
///   a finite safe classification or generic actionable hint.
fn classify_device_poll_failure(
    status: reqwest::StatusCode,
    raw_body: &str,
) -> AppResult<DevicePollFlow> {
    let parsed: Option<crate::crypto::secret_json::SecretJson> =
        serde_json::from_str(raw_body).ok();

    if let Some(ref value) = parsed {
        if let Some(error) = value.get("error").and_then(serde_json::Value::as_str) {
            match error {
                "authorization_pending" => return Ok(DevicePollFlow::Pending),
                "slow_down" => return Ok(DevicePollFlow::SlowDown),
                "expired_token" => return Ok(DevicePollFlow::Expired),
                "access_denied" => return Ok(DevicePollFlow::Denied),
                _ => {}
            }
        }

        if let Some(provider_err) = token_exchange_provider_error(value) {
            return Err(provider_err);
        }
    }

    Err(AppError::BadRequest(format!(
        "Identity provider returned an error during device authorization (HTTP {}). Re-check the app credentials and try again.",
        status.as_u16()
    )))
}

/// Multi-connection OAuth refresh path: refresh an access token using the
/// `refresh_token` stored on a `UserApiKey` row, write the new tokens back
/// to the same row, and return the refreshed key.
///
/// Mirrors [`oauth_flow::refresh_oauth_token`] (which operates on
/// `UserProviderToken`) but for keys minted via the multi-connection
/// add path. Crucially:
///
/// - **OAuth client credentials**: if the key carries user-provided BYO
///   creds (`user_oauth_client_id_encrypted` set — the Lark / Feishu
///   case), they are decrypted from the key itself. Otherwise the
///   `ProviderConfig` client_id (and optional secret) is used (the
///   codex / device-code case where NyxID owns the OAuth client). This
///   avoids consulting `user_provider_credentials`, which is single-tenant
///   per `(user, provider)` and can't represent two different Lark
///   Custom Apps owned by the same user.
///
/// - **Token storage**: success writes new `access_token_encrypted`,
///   `refresh_token_encrypted` (if returned), `expires_at`,
///   `last_used_at`, `status: "active"`, and clears `error_message`
///   directly on the `UserApiKey` row by `_id`. No write to
///   `user_provider_tokens`.
///
/// - **Failure**: writes `status: "failed"` (intentional — `auth-flow-
///   polling.ts` treats `failed` as terminal; using `refresh_failed`
///   would silently leave the wizard polling until timeout) and a
///   finite safe error classification. Then returns
///   `AppError::Internal`. Lark / Feishu return HTTP 200 with a non-zero
///   `code` on failure (rather than a 4xx body); both shapes are handled
///   and both write `status: "failed"`.
///
/// Caller (`proxy_service::maybe_refresh_provider_backed_api_key`)
/// reaches this path only when `api_key.connection_id.is_some()`.
///
pub async fn refresh_user_api_key_in_place(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    api_key: &UserApiKey,
    notifier: Option<&ConnectionExpiryNotifier>,
) -> AppResult<UserApiKey> {
    refresh_user_api_key_with_runtime(
        db,
        encryption_keys,
        api_key,
        notifier,
        coordination_service::cluster_lease_runtime(),
    )
    .await
}

pub(crate) fn user_api_key_refresh_lease_name(api_key_id: &str) -> String {
    format!("oauth-refresh:user-api-key:{api_key_id}")
}

fn same_user_api_key_refresh_revision(expected: &UserApiKey, current: &UserApiKey) -> bool {
    expected.credential_epoch == current.credential_epoch
        && expected.updated_at.timestamp_millis() == current.updated_at.timestamp_millis()
        && expected.refresh_token_encrypted == current.refresh_token_encrypted
}

async fn load_user_api_key(db: &mongodb::Database, api_key_id: &str) -> AppResult<UserApiKey> {
    crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
        .find_one(doc! { "_id": api_key_id })
        .await?
        .ok_or_else(|| AppError::NotFound("OAuth credential no longer exists".to_string()))
}

/// Wait for a lease holder to change the credential revision or release its
/// lease. Acquiring the released lease proves that an unchanged row is the
/// outcome of a completed or expired refresh attempt, not an active winner.
async fn wait_for_concurrent_refresh<T, Load, LoadFuture, SameRevision>(
    db: &mongodb::Database,
    lease_name: &str,
    expected: &T,
    runtime: &ClusterLeaseRuntime,
    mut load: Load,
    same_revision: SameRevision,
) -> AppResult<T>
where
    Load: FnMut() -> LoadFuture,
    LoadFuture: std::future::Future<Output = AppResult<T>>,
    SameRevision: Fn(&T, &T) -> bool,
{
    let deadline = tokio::time::Instant::now() + runtime.ttl.saturating_add(runtime.renew_interval);
    let poll_interval = runtime
        .contender_wait()
        .max(std::time::Duration::from_millis(1));
    let mut observed_initial_revision = false;

    loop {
        let current = load().await?;
        if !same_revision(expected, &current) {
            return Ok(current);
        }
        if !observed_initial_revision {
            runtime.notify_contender_observed();
            observed_initial_revision = true;
        }

        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(AppError::Conflict(
                "OAuth credential refresh is still in progress".to_string(),
            ));
        }

        if let Some(lease) = runtime.acquire(db, lease_name).await? {
            let outcome = load().await;
            if let Err(error) = LeaseStore::release(db, &lease).await {
                tracing::warn!(lease_name = %lease.name, error = %error, "Failed to release OAuth refresh outcome lease");
            }
            return outcome;
        }

        tokio::time::sleep(poll_interval.min(deadline.saturating_duration_since(now))).await;
    }
}

async fn refresh_user_api_key_with_runtime(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    api_key: &UserApiKey,
    notifier: Option<&ConnectionExpiryNotifier>,
    runtime: &ClusterLeaseRuntime,
) -> AppResult<UserApiKey> {
    let lease_name = user_api_key_refresh_lease_name(&api_key.id);
    let Some(lease) = runtime.acquire(db, &lease_name).await? else {
        return wait_for_concurrent_refresh(
            db,
            &lease_name,
            api_key,
            runtime,
            || load_user_api_key(db, &api_key.id),
            same_user_api_key_refresh_revision,
        )
        .await;
    };

    let current = load_user_api_key(db, &api_key.id).await?;
    if !same_user_api_key_refresh_revision(api_key, &current)
        || current.status != "active"
        || current.credential_type != "oauth2"
    {
        if let Err(error) = LeaseStore::release(db, &lease).await {
            tracing::warn!(lease_name = %lease.name, error = %error, "Failed to release OAuth refresh lease");
        }
        return Ok(current);
    }
    if current.refresh_token_encrypted.is_none() {
        if let Err(error) = LeaseStore::release(db, &lease).await {
            tracing::warn!(lease_name = %lease.name, error = %error, "Failed to release OAuth refresh lease");
        }
        return Err(AppError::Internal(
            "UserApiKey missing refresh_token for refresh".to_string(),
        ));
    }

    let result = runtime
        .run_while_renewed(
            db,
            &lease,
            refresh_user_api_key_under_lease(db, encryption_keys, &current, notifier),
        )
        .await;
    if let Err(error) = LeaseStore::release(db, &lease).await {
        tracing::warn!(lease_name = %lease.name, error = %error, "Failed to release OAuth refresh lease");
    }

    match result {
        Some(result) => result,
        None => load_user_api_key(db, &api_key.id).await,
    }
}

async fn refresh_user_api_key_under_lease(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    api_key: &UserApiKey,
    notifier: Option<&ConnectionExpiryNotifier>,
) -> AppResult<UserApiKey> {
    let raw = db
        .collection::<bson::Document>(USER_API_KEYS)
        .find_one(doc! {"_id":&api_key.id})
        .await?
        .ok_or_else(|| AppError::Conflict("Credential disappeared before refresh".into()))?;
    let stored: UserApiKey = bson::from_document(raw.clone())
        .map_err(|_| AppError::Internal("Invalid credential storage".into()))?;
    if stored.user_id != api_key.user_id
        || stored.credential_epoch != api_key.credential_epoch
        || stored.secret_context_versions != api_key.secret_context_versions
        || stored.updated_at.timestamp_millis() != api_key.updated_at.timestamp_millis()
        || stored.refresh_token_encrypted != api_key.refresh_token_encrypted
    {
        return Err(AppError::Conflict(
            "Credential changed before refresh".into(),
        ));
    }
    let predicate = super::credential_record_service::exact_source_filter(USER_API_KEYS, &raw)?;
    let provider_id = api_key.provider_config_id.as_deref().ok_or_else(|| {
        AppError::Internal(
            "refresh_user_api_key_in_place: UserApiKey missing provider_config_id".to_string(),
        )
    })?;
    let provider = db
        .collection::<ProviderConfig>(PROVIDER_CONFIGS)
        .find_one(doc! { "_id": provider_id })
        .await?
        .ok_or_else(|| AppError::Internal("Provider config not found for refresh".to_string()))?;

    if let Some(profile) = &provider.apex_profile {
        if !provider.is_active {
            return Err(super::apex_oauth_service::reconnect());
        }
        super::apex_oauth_service::validate_token(db, Some(encryption_keys), &provider, api_key)
            .await?;
        super::apex_oauth_service::connection_resource(
            db,
            &provider,
            api_key.connection_id.as_deref(),
        )
        .await?;
        if !profile.refresh_supported || api_key.refresh_token_encrypted.is_none() {
            return Err(super::apex_oauth_service::reconnect());
        }
    }
    let token_url = provider.token_url.as_ref().ok_or_else(|| {
        AppError::Internal("OAuth provider missing token_url for refresh".to_string())
    })?;

    let credentials = user_credentials_service::decrypt_claimed_key_oauth_credentials(
        encryption_keys,
        &provider,
        api_key,
    )
    .await?;
    let enc_refresh = api_key
        .refresh_token_encrypted
        .as_deref()
        .ok_or_else(|| AppError::Internal("UserApiKey missing refresh token".into()))?;
    let refresh_token =
        super::credential_record_service::CredentialRecord::key_with_apex_admission(api_key)
            .text(encryption_keys, "refresh_token_encrypted", enc_refresh)
            .await?;

    let params = zeroize::Zeroizing::new(vec![
        ("grant_type".to_string(), "refresh_token".to_string()),
        ("refresh_token".to_string(), refresh_token.to_string()),
    ]);
    let request =
        super::oauth_client_auth::token_request(&provider, &credentials, token_url, &params)?;

    let lifecycle_owner = super::erasure_admission::credential_owner(db, &api_key.user_id).await?;
    let attempt = super::personal_erasure_service::issuance::begin(
        db,
        &lifecycle_owner,
        &api_key.user_id,
        &api_key.id,
        &provider.id,
    )
    .await?;
    let response = request
        .send()
        .await
        .map_err(|_| AppError::Internal("Token refresh request failed".into()))?;

    let status = response.status();
    let response_body = Zeroizing::new(
        response
            .text()
            .await
            .map_err(|_| AppError::Internal("Token refresh response could not be read".into()))?,
    );
    super::personal_erasure_service::issuance::observe_body(
        db,
        encryption_keys,
        &attempt,
        &lifecycle_owner,
        &provider,
        &credentials,
        &response_body,
    )
    .await?;

    if !status.is_success() {
        // Transient vs terminal classification (OAuth 2.0 §5.2 error
        // semantics): a 5xx from the IdP or a 429 rate-limit means the
        // refresh token is still valid — the token endpoint is just
        // unavailable right now. Marking the credential `failed` here
        // would force the user to re-authorize over a momentary blip.
        // The proactive refresh sweep makes this worse: it touches many
        // keys on a timer, so a brief provider outage overlapping a sweep
        // tick could mark a whole cohort `failed` at once. Leave the row
        // `active` and return a transient error so the next sweep tick or
        // proxy request retries (the sweep interval is itself the backoff).
        // Only 4xx client errors (invalid_grant / invalid_client) below
        // are treated as terminal and written `status: "failed"`.
        if status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            tracing::warn!(
                api_key_id = %api_key.id,
                connection_id = ?api_key.connection_id,
                %status,
                "Token refresh hit a transient IdP error; leaving key active for retry"
            );
            return Err(AppError::Internal(format!(
                "Token refresh transiently failed with status {status}; left active for retry"
            )));
        }

        let body = response_body.as_str();

        // Compare-and-set guard: a concurrent successful refresh on the
        // same key races us. If it landed first, `updated_at` has moved
        // off `api_key.updated_at` and we must NOT clobber the
        // freshly-active row with `failed`. The `status` predicate
        // additionally refuses to resurrect a row the user has revoked
        // out from under the refresh (or that a sibling already marked
        // `failed` — same outcome, redundant write avoided).
        let error_message = super::provider_diagnostics::refresh_failure(status, body);
        let transitioned = connection_expiry_service::transition_oauth_key_to_dead(
            db,
            api_key,
            "failed",
            &error_message,
            notifier,
        )
        .await?;

        if !transitioned {
            // Lost the race to a concurrent write. Either a sibling
            // refresh succeeded (and the live row is active with a
            // fresh token), or the user revoked the key, or another
            // failure write got there first. In all three cases the
            // live state is more correct than ours.
            tracing::info!(
                api_key_id = %api_key.id,
                connection_id = ?api_key.connection_id,
                "Refresh failure write lost CAS — live row already updated by a concurrent operation"
            );
        }

        return Err(AppError::Internal(format!(
            "Token refresh failed with status {status}"
        )));
    }

    let token_data: crate::crypto::secret_json::SecretJson =
        serde_json::from_str(&response_body)
            .map_err(|_| AppError::Internal("Invalid token refresh response".into()))?;
    let token_data = &token_data.0;

    // Lark / Feishu return HTTP 200 with a non-zero `code` field on
    // refresh failure (e.g. `{code: 99991663, msg: "invalid refresh
    // token"}`). Treat this as a refresh failure: write `status:
    // "failed"` so the wizard polling exits and the user knows the
    // refresh didn't succeed. Without this branch the function would
    // fall through to the missing-access_token error below and leave
    // the row in `active` with a stale token (the exact silent-failure
    // mode the design doc set out to avoid).
    if token_data
        .get("code")
        .and_then(|value| value.as_i64())
        .is_some_and(|code| code != 0)
    {
        let error =
            super::provider_diagnostics::rejection(token_data).expect("nonzero provider code");
        let error_message = format!("Refresh failed ({}): {}", error.code, error.message);
        let transitioned = connection_expiry_service::transition_oauth_key_to_dead(
            db,
            api_key,
            "failed",
            &error_message,
            notifier,
        )
        .await?;

        if !transitioned {
            tracing::info!(
                api_key_id = %api_key.id,
                connection_id = ?api_key.connection_id,
                "Refresh failure write lost CAS — live row already updated by a concurrent operation"
            );
        }

        return Err(AppError::Internal(
            "Token refresh failed (provider returned non-zero code)".to_string(),
        ));
    }

    let payload = oauth_token_payload(token_data);
    super::personal_erasure_service::issuance::received(
        db,
        encryption_keys,
        &attempt,
        &lifecycle_owner,
        &provider,
        &credentials,
        crate::services::personal_erasure_service::issuance::IssuedTokens {
            access: payload["access_token"].as_str(),
            refresh: payload["refresh_token"].as_str(),
        },
    )
    .await?;
    let new_access_token = payload["access_token"].as_str().ok_or_else(|| {
        AppError::Internal("Missing access_token in refresh response".to_string())
    })?;
    let new_refresh_token = payload["refresh_token"].as_str();
    let expires_in = oauth_flow::token_expires_in(&provider, payload).or_else(|| {
        provider
            .apex_profile
            .as_ref()
            .and_then(|p| p.token_lifetime_secs)
    });
    let new_scope = payload["scope"].as_str();
    let apex_resource = super::apex_oauth_service::connection_resource(
        db,
        &provider,
        api_key.connection_id.as_deref(),
    )
    .await?;
    super::apex_oauth_service::validate_scopes(apex_resource.as_ref(), new_scope)?;
    if provider.apex_profile.is_some() {
        if expires_in.is_none_or(|s| s <= 0 || s > 86400) {
            return Err(super::apex_oauth_service::reconnect());
        }
        let live = super::provider_service::get_provider(db, &provider.id).await?;
        if !live.is_active
            || super::apex_oauth_service::revision(&live)
                != super::apex_oauth_service::revision(&provider)
        {
            return Err(super::apex_oauth_service::reconnect());
        }
    }
    let now = Utc::now();

    use super::credential_record_service as records;
    let mut versions = api_key.secret_context_versions.clone();
    let access_enc = records::encrypt(
        encryption_keys,
        USER_API_KEYS,
        &api_key.id,
        &api_key.user_id,
        "access_token_encrypted",
        new_access_token.as_bytes(),
    )
    .await?;
    records::mark_version(&mut versions, encryption_keys, "access_token_encrypted");
    let observed_source = if api_key.user_oauth_client_id_encrypted.is_some() {
        super::oauth_app_source::OAuthAppSource::Byo
    } else {
        super::oauth_app_source::OAuthAppSource::Platform
    };
    let mut set_doc = doc! {
        "access_token_encrypted": bson::Binary {
            subtype: bson::spec::BinarySubtype::Generic,
            bytes: access_enc,
        },
        "status": "active",
        "error_message": bson::Bson::Null,
        "last_used_at": bson::DateTime::from_chrono(now),
        "updated_at": bson::DateTime::from_chrono(now),
        "oauth_app_observation": {
            "source": observed_source.as_str(),
            "credential_epoch": api_key.credential_epoch,
            "observed_at": bson::DateTime::from_chrono(now),
        },
    };
    if let Some(app) = api_key
        .oauth_app_observation
        .as_ref()
        .and_then(|o| o.issuing_app.as_ref())
    {
        let mut app = app.clone();
        app.configuration_revision = provider
            .client_assertion
            .as_ref()
            .ok_or_else(super::apex_oauth_service::reconnect)?
            .revision;
        set_doc
            .get_document_mut("oauth_app_observation")
            .map_err(|_| AppError::Internal("Missing OAuth observation".into()))?
            .insert(
                "issuing_app",
                bson::to_bson(&app)
                    .map_err(|_| AppError::Internal("Invalid issuing app".into()))?,
            );
    }
    if let Some(exp) = expires_in {
        let new_expires = now + Duration::seconds(exp);
        set_doc.insert("expires_at", bson::DateTime::from_chrono(new_expires));
    }
    if let Some(rt) = new_refresh_token {
        let rt_enc = records::encrypt(
            encryption_keys,
            USER_API_KEYS,
            &api_key.id,
            &api_key.user_id,
            "refresh_token_encrypted",
            rt.as_bytes(),
        )
        .await?;
        records::mark_version(&mut versions, encryption_keys, "refresh_token_encrypted");
        set_doc.insert(
            "refresh_token_encrypted",
            bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes: rt_enc,
            },
        );
    }
    if let Some(scope) = new_scope {
        set_doc.insert("token_scopes", scope);
    }

    set_doc.insert(
        records::VERSIONS,
        bson::to_bson(&versions)
            .map_err(|_| AppError::Internal("Invalid credential version map".into()))?,
    );
    let update = super::personal_erasure_service::issuance::installing(
        &attempt,
        super::personal_erasure_service::issuance::key_mutation(
            doc! {"_id":&api_key.id},
            &set_doc.clone(),
            new_access_token,
            new_refresh_token,
            crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
                .update_one(predicate, doc! { "$set": set_doc })
                .routine_refresh()
                .into_future(),
        ),
    )
    .await??;

    let refreshed = crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
        .find_one(doc! { "_id": &api_key.id })
        .await?
        .ok_or_else(|| {
            AppError::Internal(
                "UserApiKey disappeared after refresh_user_api_key_in_place".to_string(),
            )
        })?;

    if update.modified_count == 1 {
        super::personal_erasure_service::issuance::settled(db, &attempt, true).await?;
    }
    if update.modified_count == 1 {
        tracing::info!(
            user_id = %api_key.user_id,
            connection_id = ?api_key.connection_id,
            provider_id = %provider_id,
            "UserApiKey OAuth tokens refreshed in place (multi-connection path)"
        );
    } else {
        tracing::info!(
            api_key_id = %api_key.id,
            "OAuth refresh result discarded because the credential revision changed"
        );
    }

    Ok(refreshed)
}

/// Tally of a single proactive refresh sweep, returned for logging/tests.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RefreshSweepReport {
    /// Candidate keys that matched the expiring-soon query.
    pub considered: usize,
    /// Keys whose access token was refreshed successfully.
    pub refreshed: usize,
    /// Keys whose refresh attempt failed (already marked failed in place
    /// by `refresh_user_api_key_in_place`; counted here for visibility).
    pub failed: usize,
}

/// Proactively refresh multi-connection OAuth access tokens that expire
/// within `window`. Runs on a timer from `main.rs` so a token stays warm
/// even for services that aren't proxied frequently, and so a dead
/// refresh token (e.g. a revoked Google grant) surfaces as `status:
/// "failed"` promptly instead of on the next user proxy attempt.
///
/// Scope is intentionally limited to rows that:
///   - are `credential_type == "oauth2"` and `status == "active"`
///   - carry both a `refresh_token` and a `connection_id` (the
///     multi-connection path `refresh_user_api_key_in_place` handles;
///     legacy `connection_id: null` rows still refresh lazily at proxy
///     time and are left alone here to avoid the provider-token sync
///     dance)
///   - have an `expires_at` at or before `now + window`
///
/// This does NOT extend refresh-token lifetime: a Google app left in
/// "Testing" publishing status still expires its refresh tokens after 7
/// days, and a connection authorized before refresh tokens were issued
/// has nothing to refresh. Both cases land as `status: "failed"` here.
///
/// Every candidate is claimed through the same per-key Mongo lease used by
/// proxy-time refresh, so replicas cannot concurrently spend a rotating
/// refresh token.
pub async fn refresh_expiring_oauth_keys(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    window: Duration,
    notifier: Option<&ConnectionExpiryNotifier>,
) -> AppResult<RefreshSweepReport> {
    if super::user_api_key_service::expire_pending_channel_connections(db)
        .await
        .is_err()
    {
        tracing::warn!("Pending channel connection expiry failed; continuing OAuth refresh sweep");
    }
    let deadline = Utc::now() + window;
    let candidates: Vec<UserApiKey> =
        crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
            .find(doc! {
                "credential_type": "oauth2",
                "status": "active",
                "connection_id": { "$ne": null },
                "refresh_token_encrypted": { "$ne": null },
                "expires_at": { "$ne": null, "$lte": bson::DateTime::from_chrono(deadline) },
            })
            .await?
            .try_collect()
            .await?;

    let mut report = RefreshSweepReport {
        considered: candidates.len(),
        ..Default::default()
    };

    for key in &candidates {
        let Some(_claim) = super::shutdown::process().background() else {
            break;
        };
        match refresh_user_api_key_in_place(db, encryption_keys, key, notifier).await {
            Ok(_) => report.refreshed += 1,
            Err(error) => {
                // `refresh_user_api_key_in_place` already persists a
                // `status: "failed"` + audit event for provider-side
                // (4xx/Lark-code) failures. Internal errors (decrypt,
                // network) leave the row active so a later sweep or
                // proxy-time refresh can retry. Either way, don't let one
                // bad key abort the rest of the sweep.
                report.failed += 1;
                tracing::warn!(
                    user_id = %key.user_id,
                    connection_id = ?key.connection_id,
                    error = %error,
                    "proactive OAuth refresh failed for key; continuing sweep"
                );
            }
        }
    }

    if report.considered > 0 {
        tracing::info!(
            considered = report.considered,
            refreshed = report.refreshed,
            failed = report.failed,
            "proactive OAuth refresh sweep complete"
        );
    }

    Ok(report)
}

fn provider_token_refresh_lease_name(token_id: &str) -> String {
    format!("oauth-refresh:user-provider-token:{token_id}")
}

fn same_provider_token_refresh_revision(
    expected: &UserProviderToken,
    current: &UserProviderToken,
) -> bool {
    expected.state_version == current.state_version
        && expected.user_id == current.user_id
        && expected.provider_config_id == current.provider_config_id
        && expected.secret_context_versions == current.secret_context_versions
        && expected.credential_user_id == current.credential_user_id
        && expected.updated_at.timestamp_millis() == current.updated_at.timestamp_millis()
        && expected.refresh_token_encrypted == current.refresh_token_encrypted
}

async fn load_provider_token(
    db: &mongodb::Database,
    token_id: &str,
) -> AppResult<UserProviderToken> {
    db.collection::<UserProviderToken>(COLLECTION_NAME)
        .find_one(doc! { "_id": token_id })
        .await?
        .ok_or_else(|| AppError::NotFound("OAuth credential no longer exists".to_string()))
}

async fn decrypt_provider_access_token(
    encryption_keys: &EncryptionKeys,
    token: &UserProviderToken,
) -> AppResult<zeroize::Zeroizing<String>> {
    if !matches!(token.status.as_str(), "active" | "expired") {
        return Err(AppError::Internal(
            "OAuth credential is no longer active".to_string(),
        ));
    }
    let encrypted = token.access_token_encrypted.as_ref().ok_or_else(|| {
        AppError::Internal("OAuth token missing encrypted access_token".to_string())
    })?;
    super::credential_record_service::CredentialRecord::token(token)
        .text(encryption_keys, "access_token_encrypted", encrypted)
        .await
}

async fn refresh_provider_token_with_runtime(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    token: &UserProviderToken,
    runtime: &ClusterLeaseRuntime,
) -> AppResult<zeroize::Zeroizing<String>> {
    let lease_name = provider_token_refresh_lease_name(&token.id);
    let Some(lease) = runtime.acquire(db, &lease_name).await? else {
        let current = wait_for_concurrent_refresh(
            db,
            &lease_name,
            token,
            runtime,
            || load_provider_token(db, &token.id),
            same_provider_token_refresh_revision,
        )
        .await?;
        return decrypt_provider_access_token(encryption_keys, &current).await;
    };

    let current = load_provider_token(db, &token.id).await?;
    let still_needs_refresh = current
        .expires_at
        .is_some_and(|expires_at| expires_at <= Utc::now() + Duration::minutes(5));
    if !same_provider_token_refresh_revision(token, &current)
        || !matches!(current.status.as_str(), "active" | "expired")
        || current.refresh_token_encrypted.is_none()
        || !still_needs_refresh
    {
        if let Err(error) = LeaseStore::release(db, &lease).await {
            tracing::warn!(lease_name = %lease.name, error = %error, "Failed to release OAuth refresh lease");
        }
        return decrypt_provider_access_token(encryption_keys, &current).await;
    }

    let result = runtime
        .run_while_renewed(
            db,
            &lease,
            oauth_flow::refresh_oauth_token(db, encryption_keys, &current),
        )
        .await;
    if let Err(error) = LeaseStore::release(db, &lease).await {
        tracing::warn!(lease_name = %lease.name, error = %error, "Failed to release OAuth refresh lease");
    }

    match result {
        Some(Ok(access_token)) => Ok(access_token),
        Some(Err(AppError::Conflict(_))) | None => {
            let current = load_provider_token(db, &token.id).await?;
            decrypt_provider_access_token(encryption_keys, &current).await
        }
        Some(Err(error)) => Err(error),
    }
}

/// Get a user's decrypted token for a provider, with lazy refresh for OAuth tokens.
pub async fn get_active_token(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    provider_id: &str,
    notifier: Option<&ConnectionExpiryNotifier>,
) -> AppResult<DecryptedProviderToken> {
    let token = db
        .collection::<UserProviderToken>(COLLECTION_NAME)
        .find_one(doc! {
            "user_id": user_id,
            "provider_config_id": provider_id,
            "status": { "$in": ["active", "expired"] },
        })
        .await?
        .ok_or_else(|| AppError::NotFound("No active token found for this provider".to_string()))?;

    materialize_active_provider_token(db, encryption_keys, user_id, provider_id, token, notifier)
        .await
}

/// Materialize only the legacy token lineage captured by an exact approval's
/// read-only optional-provider snapshot. Refresh may change token bytes, but
/// replacement/revocation must never substitute another authorization.
pub(crate) async fn get_active_token_at_revision(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    expected: &UserProviderToken,
    notifier: Option<&ConnectionExpiryNotifier>,
) -> AppResult<DecryptedProviderToken> {
    let current = load_provider_token(db, &expected.id).await?;
    let same_authority = |token: &UserProviderToken| {
        token.user_id == expected.user_id
            && token.provider_config_id == expected.provider_config_id
            && token.state_version == expected.state_version
            && token.token_type == expected.token_type
            && matches!(token.status.as_str(), "active" | "expired")
            && token.api_key_encrypted.is_some() == expected.api_key_encrypted.is_some()
            && token.access_token_encrypted.is_some() == expected.access_token_encrypted.is_some()
    };
    if !same_authority(&current) {
        return Err(AppError::Conflict(
            "Optional provider credential changed".into(),
        ));
    }
    let result = materialize_active_provider_token(
        db,
        encryption_keys,
        &expected.user_id,
        &expected.provider_config_id,
        current,
        notifier,
    )
    .await;
    // Lazy refresh can await the provider and observe a concurrent replacement.
    // Check the pinned lineage again before releasing any plaintext credential.
    if !same_authority(&load_provider_token(db, &expected.id).await?) {
        return Err(AppError::Conflict(
            "Optional provider credential changed".into(),
        ));
    }
    result
}

async fn materialize_active_provider_token(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    provider_id: &str,
    token: UserProviderToken,
    notifier: Option<&ConnectionExpiryNotifier>,
) -> AppResult<DecryptedProviderToken> {
    if super::apex_oauth_service::provider_is_managed(db, provider_id).await? {
        return Err(super::apex_oauth_service::reconnect());
    }
    // Update last_used_at
    let now = Utc::now();
    db.collection::<UserProviderToken>(COLLECTION_NAME)
        .update_one(
            doc! { "_id": &token.id },
            doc! { "$set": { "last_used_at": bson::DateTime::from_chrono(now) } },
        )
        .await?;

    match token.token_type.as_str() {
        "api_key" => {
            let encrypted = token.api_key_encrypted.as_ref().ok_or_else(|| {
                AppError::Internal("API key token missing encrypted key".to_string())
            })?;
            let decrypted = super::credential_record_service::CredentialRecord::token(&token)
                .text(encryption_keys, "api_key_encrypted", encrypted)
                .await?;

            Ok(DecryptedProviderToken {
                token_type: "api_key".to_string(),
                access_token: None,
                api_key: Some(decrypted),
            })
        }
        "oauth2" => {
            // Check if token needs refresh (5-minute buffer)
            let needs_refresh = token
                .expires_at
                .is_some_and(|exp| exp <= now + Duration::minutes(5));

            if needs_refresh && token.refresh_token_encrypted.is_some() {
                match refresh_provider_token_with_runtime(
                    db,
                    encryption_keys,
                    &token,
                    coordination_service::cluster_lease_runtime(),
                )
                .await
                {
                    Ok(new_access_token) => {
                        return Ok(DecryptedProviderToken {
                            token_type: "oauth2".to_string(),
                            access_token: Some(new_access_token),
                            api_key: None,
                        });
                    }
                    Err(error @ AppError::Conflict(_)) => return Err(error),
                    Err(e) => {
                        if let Err(transition_error) =
                            transition_legacy_keys_from_stored_token_state(db, &token, notifier)
                                .await
                        {
                            tracing::warn!(
                                user_id = %user_id,
                                provider_id = %provider_id,
                                error = %transition_error,
                                "Failed to transition legacy keys after OAuth refresh failure"
                            );
                        }
                        tracing::warn!(
                            user_id = %user_id,
                            provider_id = %provider_id,
                            error = %e,
                            "Token refresh failed, attempting to use existing token"
                        );
                        // Fall through to return existing token
                    }
                }
            }

            let encrypted = token.access_token_encrypted.as_ref().ok_or_else(|| {
                AppError::Internal("OAuth token missing encrypted access_token".to_string())
            })?;
            let decrypted = super::credential_record_service::CredentialRecord::token(&token)
                .text(encryption_keys, "access_token_encrypted", encrypted)
                .await?;

            Ok(DecryptedProviderToken {
                token_type: "oauth2".to_string(),
                access_token: Some(decrypted),
                api_key: None,
            })
        }
        other => Err(AppError::Internal(format!("Unknown token type: {other}"))),
    }
}

async fn transition_legacy_keys_from_stored_token_state(
    db: &mongodb::Database,
    attempted_token: &UserProviderToken,
    notifier: Option<&ConnectionExpiryNotifier>,
) -> AppResult<u64> {
    let Some(stored_token) = db
        .collection::<UserProviderToken>(COLLECTION_NAME)
        .find_one(doc! { "_id": &attempted_token.id })
        .await?
    else {
        return Ok(0);
    };

    if !matches!(stored_token.status.as_str(), "refresh_failed" | "expired") {
        return Ok(0);
    }

    let error_message = stored_token.error_message.as_deref().unwrap_or_else(|| {
        if stored_token.status == "expired" {
            "OAuth token expired; reconnect required"
        } else {
            "OAuth token refresh failed; reconnect required"
        }
    });
    connection_expiry_service::transition_legacy_oauth_keys_to_dead(
        db,
        &stored_token.user_id,
        &stored_token.provider_config_id,
        &stored_token.status,
        error_message,
        notifier,
    )
    .await
}

/// Atomically claim the currently active provider token by its observed `_id`.
/// A callback replacement receives a new `_id` and cannot be captured by this claim.
#[cfg(test)]
pub async fn claim_provider_token_by_id(
    db: &mongodb::Database,
    user_id: &str,
    token_id: &str,
) -> AppResult<Option<UserProviderToken>> {
    let context = (db, user_id, token_id);
    super::transaction_service::run_db_only(db, &context, |tx, &(db, user_id, token_id)| {
        Box::pin(claim_provider_token_in_session(
            db, user_id, token_id, None, tx,
        ))
    })
    .await
}

pub(super) async fn claim_provider_token_in_session(
    db: &mongodb::Database,
    user_id: &str,
    token_id: &str,
    expected_state_version: Option<i64>,
    tx: &mut mongodb::ClientSession,
) -> AppResult<Option<UserProviderToken>> {
    let collection = db.collection::<UserProviderToken>(COLLECTION_NAME);
    if let Some(expected) = expected_state_version {
        let current = collection
            .find_one(doc! {"_id":token_id,"user_id":user_id})
            .session(&mut *tx)
            .await?;
        if current.is_some_and(|token| token.state_version != expected) {
            return Err(AppError::Conflict(
                "the provider token changed since this action was prepared".into(),
            ));
        }
    }
    let mut filter = doc! {"_id":token_id,"user_id":user_id,"status":{"$ne":"revoked"}};
    if let Some(expected) = expected_state_version {
        filter.insert(
            "$expr",
            doc! {"$eq":[{"$ifNull":["$state_version",0_i64]},expected]},
        );
    }
    let claimed = collection.find_one_and_update(filter, vec![doc! {"$set":{
                "status":"revoked","api_key_encrypted":bson::Bson::Null,
                "access_token_encrypted":bson::Bson::Null,"refresh_token_encrypted":bson::Bson::Null,
                "secret_context_versions":{"$literal":{}},
                "updated_at":bson::DateTime::from_chrono(Utc::now()),
                "state_version":{"$add":[{"$ifNull":["$state_version",0_i64]},1_i64]},
            }}]).return_document(ReturnDocument::Before).session(&mut *tx).await?;
    Ok(claimed)
}

fn build_user_token_summary(
    token: &UserProviderToken,
    provider: Option<&ProviderConfig>,
) -> UserProviderTokenSummary {
    let (provider_name, provider_slug, provider_type) = match provider {
        Some(p) => (p.name.clone(), p.slug.clone(), p.provider_type.clone()),
        None => (
            "Unknown".to_string(),
            "unknown".to_string(),
            token.token_type.clone(),
        ),
    };

    UserProviderTokenSummary {
        provider_config_id: token.provider_config_id.clone(),
        provider_name,
        provider_slug,
        provider_type,
        token_type: token.token_type.clone(),
        status: token.status.clone(),
        label: token.label.clone(),
        gateway_url: token.gateway_url.clone(),
        expires_at: token.expires_at.map(|dt| dt.to_rfc3339()),
        last_used_at: token.last_used_at.map(|dt| dt.to_rfc3339()),
        connected_at: token.created_at.to_rfc3339(),
        metadata: token.metadata.clone(),
    }
}

/// List all providers the user has connected to, with status.
///
/// Uses a single batch query for provider lookups (CR-4/5/6: fix N+1).
pub async fn list_user_tokens(
    db: &mongodb::Database,
    user_id: &str,
) -> AppResult<Vec<UserProviderTokenSummary>> {
    let tokens: Vec<UserProviderToken> = db
        .collection::<UserProviderToken>(COLLECTION_NAME)
        .find(doc! { "user_id": user_id, "status": { "$ne": "revoked" } })
        .await?
        .try_collect()
        .await?;

    if tokens.is_empty() {
        return Ok(vec![]);
    }

    // Batch fetch all providers in a single query
    let provider_ids: Vec<&str> = tokens
        .iter()
        .map(|t| t.provider_config_id.as_str())
        .collect();
    let providers: Vec<ProviderConfig> = db
        .collection::<ProviderConfig>(PROVIDER_CONFIGS)
        .find(doc! { "_id": { "$in": &provider_ids } })
        .await?
        .try_collect()
        .await?;
    let provider_map: HashMap<&str, &ProviderConfig> =
        providers.iter().map(|p| (p.id.as_str(), p)).collect();

    let summaries = tokens
        .iter()
        .map(|token| {
            build_user_token_summary(
                token,
                provider_map.get(token.provider_config_id.as_str()).copied(),
            )
        })
        .collect();

    Ok(summaries)
}

impl std::fmt::Debug for DecryptedProviderToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecryptedProviderToken")
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DevicePollFlow, build_telegram_identity_metadata, build_telegram_identity_update_doc,
        build_user_token_summary, chat_attempt_nonce_from_state, classify_device_poll_failure,
        ensure_additional_scopes_supported, merge_scopes, normalize_telegram_bot_api_key,
        oauth_token_payload, parse_additional_scopes, parse_token_exchange_response,
        poll_device_code, resolve_scope_param, token_exchange_provider_error,
    };
    use crate::crypto::telegram::TelegramLoginData;
    use crate::errors::AppError;
    use crate::models::oauth_state::{COLLECTION_NAME as OAUTH_STATES, OAuthState};
    use crate::models::provider_config::ProviderConfig;
    use crate::models::user_provider_token::UserProviderToken;
    use crate::services::credential_record_service::fixtures;
    use crate::services::oauth_flow;
    use chrono::Utc;
    use mongodb::bson::{self, Bson};
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;

    #[tokio::test]
    async fn device_poll_respects_provider_interval_before_upstream_work() {
        let Some(db) = connect_test_database("device_poll_interval_guard").await else {
            return;
        };
        let now = Utc::now();
        let state_id = uuid::Uuid::new_v4().to_string();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        db.collection::<OAuthState>(OAUTH_STATES)
            .insert_one(OAuthState {
                apex_issuing_app: None,
                apex_revision: None,
                launch_proof_hash: None,
                pending_callback: None,
                id: state_id.clone(),
                user_id: user_id.clone(),
                history_context: None,
                provider_config_id: provider_id.clone(),
                code_verifier: None,
                device_code_encrypted: None,
                user_code_encrypted: None,
                poll_interval: Some(10),
                last_polled_at: Some(now),
                target_user_id: None,
                credential_user_id: None,
                connection_id: None,
                connect_link_id: None,
                redirect_path: None,
                app_return_uri: None,
                flow_kind: None,
                attempt_nonce: None,
                authorization_nonce: None,
                consumed: false,
                expires_at: now + Duration::minutes(5),
                created_at: now,
            })
            .await
            .unwrap();
        let keys = test_encryption_keys();
        let early = poll_device_code(&db, &keys, &user_id, &provider_id, &state_id)
            .await
            .unwrap();
        assert_eq!(early.status, "pending");
        assert_eq!(early.interval, Some(10));

        db.collection::<OAuthState>(OAUTH_STATES)
            .update_one(
                doc! { "_id": &state_id },
                doc! { "$set": { "last_polled_at": bson::DateTime::from_chrono(now - Duration::seconds(11)) } },
            )
            .await
            .unwrap();
        let due = poll_device_code(&db, &keys, &user_id, &provider_id, &state_id).await;
        assert!(matches!(due, Err(AppError::Internal(_))));
        let stored = db
            .collection::<OAuthState>(OAUTH_STATES)
            .find_one(doc! { "_id": &state_id })
            .await
            .unwrap()
            .unwrap();
        assert!(stored.last_polled_at.unwrap() > now - Duration::seconds(10));
    }

    #[test]
    fn chat_state_discriminator_requires_canonical_uuid_v4() {
        let nonce = uuid::Uuid::new_v4().to_string();
        let state = format!("1cc_{nonce}");
        assert_eq!(chat_attempt_nonce_from_state(&state), Some(nonce.as_str()));
        for invalid in [
            nonce.as_str(),
            "1cc_not-a-uuid",
            "1cc_00000000-0000-1000-8000-000000000000",
            "1CC_00000000-0000-4000-8000-000000000000",
        ] {
            assert!(chat_attempt_nonce_from_state(invalid).is_none());
        }
    }

    fn make_provider(provider_type: &str) -> ProviderConfig {
        ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: "provider-1".to_string(),
            slug: "telegram".to_string(),
            name: "Telegram".to_string(),
            description: None,
            provider_type: provider_type.to_string(),
            authorization_url: None,
            token_url: None,
            revocation_url: None,
            revocation: None,
            default_scopes: None,
            client_id_encrypted: None,
            client_secret_encrypted: Some(vec![1, 2, 3]),
            supports_pkce: false,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: None,
            is_active: true,
            credential_mode: "admin".to_string(),
            token_endpoint_auth_method: "client_secret_post".to_string(),
            token_request_encoding: None,
            oauth_request_headers: Default::default(),
            supports_oauth_scopes: true,
            extra_auth_params: None,
            device_code_format: "rfc8628".to_string(),
            client_id_param_name: Some("NyxIdBot".to_string()),
            authorization_nonce_required: false,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn make_token(token_type: &str) -> UserProviderToken {
        let mut metadata = HashMap::new();
        metadata.insert("username".to_string(), "nyx_user".to_string());

        UserProviderToken {
            secret_context_versions: Default::default(),
            id: "token-1".to_string(),
            user_id: "user-1".to_string(),
            provider_config_id: "provider-1".to_string(),
            connection_id: None,
            credential_user_id: None,
            token_type: token_type.to_string(),
            access_token_encrypted: None,
            refresh_token_encrypted: None,
            token_scopes: None,
            expires_at: None,
            api_key_encrypted: None,
            status: "active".to_string(),
            state_version: 1,
            last_refreshed_at: None,
            last_used_at: None,
            error_message: None,
            label: None,
            metadata: Some(metadata),
            gateway_url: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn lark_and_feishu_token_exchange_use_json_body() {
        let mut provider = make_provider("oauth2");
        provider.slug = "lark".to_string();
        assert_eq!(oauth_flow::token_request_encoding(&provider), "json");

        provider.slug = "feishu".to_string();
        assert_eq!(oauth_flow::token_request_encoding(&provider), "json");
    }

    #[test]
    fn lark_token_exchange_detection_matches_known_endpoint_urls() {
        let mut provider = make_provider("oauth2");
        provider.slug = "custom-lark".to_string();
        provider.token_url =
            Some("https://open.larksuite.com/open-apis/authen/v2/oauth/token".to_string());
        assert_eq!(oauth_flow::token_request_encoding(&provider), "json");

        provider.token_url =
            Some("https://open.feishu.cn/open-apis/authen/v2/oauth/token".to_string());
        assert_eq!(oauth_flow::token_request_encoding(&provider), "json");
    }

    #[test]
    fn standard_oauth_token_exchange_uses_form_body() {
        let provider = make_provider("oauth2");
        assert_eq!(oauth_flow::token_request_encoding(&provider), "form");
    }

    #[test]
    fn params_to_json_body_preserves_token_exchange_fields() {
        let params = zeroize::Zeroizing::new(vec![
            ("grant_type".to_string(), "authorization_code".to_string()),
            ("code".to_string(), "abc123".to_string()),
            (
                "redirect_uri".to_string(),
                "http://localhost/cb".to_string(),
            ),
        ]);

        let mut provider = make_provider("oauth2");
        provider.token_request_encoding = Some("json".to_string());
        let request = oauth_flow::token_request(&provider, "https://example.com/token", &params)
            .unwrap()
            .build()
            .unwrap();
        let body: serde_json::Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();

        assert_eq!(body["grant_type"], "authorization_code");
        assert_eq!(body["code"], "abc123");
        assert_eq!(body["redirect_uri"], "http://localhost/cb");
    }

    #[test]
    fn oauth_token_payload_supports_standard_and_lark_shapes() {
        let standard = serde_json::json!({
            "access_token": "standard-access",
            "refresh_token": "standard-refresh",
        });
        assert_eq!(
            oauth_token_payload(&standard)["access_token"],
            "standard-access"
        );

        let lark = serde_json::json!({
            "code": 0,
            "msg": "success",
            "data": {
                "access_token": "lark-access",
                "refresh_token": "lark-refresh",
                "expires_in": 7200,
            }
        });
        let payload = oauth_token_payload(&lark);
        assert_eq!(payload["access_token"], "lark-access");
        assert_eq!(payload["refresh_token"], "lark-refresh");
        assert_eq!(payload["expires_in"], 7200);
    }

    /// Regression for issue #694: Lark / Feishu return HTTP 200 with a
    /// non-zero `code` + `msg` instead of an OAuth error envelope. Before the
    /// fix this surfaced as `AppError::Internal`, which `safe_error_message`
    /// flattens to the generic "An internal error occurred" string, leaving
    /// the wizard with no clue why the credential landed in `failed`. The
    /// parsed error must remain surfaceable using fixed safe diagnostics.
    #[test]
    fn lark_style_200_with_nonzero_code_surfaces_safe_classification() {
        // Lark sends HTTP 200 even on failure.
        let body = r#"{"code": 99991663, "msg": "app ticket invalid"}"#;
        let err = parse_token_exchange_response(reqwest::StatusCode::OK, body)
            .expect_err("non-zero Lark code must be an error");

        // Must NOT be Internal/DatabaseError, otherwise safe_error_message
        // would hide it behind the generic string.
        assert!(
            matches!(err, AppError::BadRequest(_)),
            "expected surfaceable BadRequest, got {err:?}"
        );
        let msg = err.to_string();
        assert!(
            msg.contains("lark_app_ticket_invalid"),
            "missing safe provider code: {msg}"
        );
        assert!(msg.contains("app ticket"), "missing provider msg: {msg}");
    }

    /// `safe_error_message` (in `handlers/user_tokens.rs`) only flattens
    /// `Internal`/`DatabaseError`. Verify the Lark error is none of those, so
    /// the actionable text reaches the user-facing redirect.
    #[test]
    fn lark_error_passes_through_safe_error_filter() {
        let body = r#"{"code": 20029, "msg": "redirect_uri mismatch"}"#;
        let err = parse_token_exchange_response(reqwest::StatusCode::OK, body)
            .expect_err("non-zero Lark code must be an error");
        // Mirror safe_error_message's filter: only Internal/DatabaseError are masked.
        let masked = matches!(err, AppError::Internal(_) | AppError::DatabaseError(_));
        assert!(!masked, "Lark error should not be masked as internal");
        assert!(err.to_string().contains("lark_redirect_uri_mismatch"));
    }

    #[test]
    fn missing_access_token_without_provider_error_is_actionable_bad_request() {
        // 200 OK, valid JSON, but no access_token and no provider error code.
        let body = r#"{"token_type": "bearer"}"#;
        let value = parse_token_exchange_response(reqwest::StatusCode::OK, body)
            .expect("body with no provider error parses as Ok value");
        // Caller path: no access_token -> token_exchange_provider_error is None
        // -> falls back to the generic-but-actionable BadRequest.
        assert!(token_exchange_provider_error(&value).is_none());
    }

    #[test]
    fn standard_oauth_error_envelope_contains_description() {
        let body = r#"{"error": "invalid_grant", "error_description": "code expired"}"#;
        let err = parse_token_exchange_response(reqwest::StatusCode::BAD_REQUEST, body)
            .expect_err("OAuth error envelope must be an error");
        assert!(matches!(err, AppError::BadRequest(_)));
        let msg = err.to_string();
        assert!(msg.contains("invalid_grant"), "msg: {msg}");
        assert!(
            !msg.contains("code expired"),
            "untrusted description: {msg}"
        );
    }

    #[test]
    fn non_success_without_envelope_does_not_leak_raw_body() {
        // A 500 with an HTML/transport body and no recognizable envelope must
        // NOT echo the raw body to the user.
        let body = "<html><body>internal proxy stack trace: secret.db.host</body></html>";
        let err = parse_token_exchange_response(reqwest::StatusCode::INTERNAL_SERVER_ERROR, body)
            .expect_err("non-2xx without envelope must be an error");
        assert!(matches!(err, AppError::BadRequest(_)));
        let msg = err.to_string();
        assert!(
            !msg.contains("secret.db.host") && !msg.contains("stack trace"),
            "raw body must not leak into user message: {msg}"
        );
        assert!(msg.contains("500"), "status code should be surfaced: {msg}");
    }

    #[test]
    fn successful_standard_response_parses_through() {
        let body = r#"{"access_token": "abc", "token_type": "bearer", "expires_in": 3600}"#;
        let value = parse_token_exchange_response(reqwest::StatusCode::OK, body)
            .expect("valid token response parses");
        assert_eq!(value["access_token"], "abc");
    }

    #[test]
    fn classify_device_poll_failure_handles_flow_control() {
        let status = reqwest::StatusCode::BAD_REQUEST;

        // Pending
        let res =
            classify_device_poll_failure(status, r#"{"error":"authorization_pending"}"#).unwrap();
        assert_eq!(res, DevicePollFlow::Pending);

        // Slow Down
        let res = classify_device_poll_failure(status, r#"{"error":"slow_down"}"#).unwrap();
        assert_eq!(res, DevicePollFlow::SlowDown);

        // Expired
        let res = classify_device_poll_failure(status, r#"{"error":"expired_token"}"#).unwrap();
        assert_eq!(res, DevicePollFlow::Expired);

        // Denied
        let res = classify_device_poll_failure(status, r#"{"error":"access_denied"}"#).unwrap();
        assert_eq!(res, DevicePollFlow::Denied);
    }

    #[test]
    fn classify_device_poll_failure_surfaces_provider_error() {
        let status = reqwest::StatusCode::BAD_REQUEST;

        // Standard OAuth provider error (RFC 6749)
        let body = r#"{"error":"invalid_client","error_description":"client secret mismatch"}"#;
        let err = classify_device_poll_failure(status, body).unwrap_err();
        assert!(matches!(err, AppError::BadRequest(_)));
        let msg = err.to_string();
        assert!(msg.contains("invalid_client"));
        assert!(!msg.contains("client secret mismatch"));

        // Lark-style non-zero code error envelope
        let body = r#"{"code": 20029, "msg": "redirect_uri mismatch"}"#;
        let err = classify_device_poll_failure(status, body).unwrap_err();
        assert!(matches!(err, AppError::BadRequest(_)));
        let msg = err.to_string();
        assert!(msg.contains("lark_redirect_uri_mismatch"));
        assert!(!msg.contains("redirect_uri mismatch"));
    }

    #[test]
    fn classify_device_poll_failure_handles_opaque_failures_without_leak() {
        let status = reqwest::StatusCode::INTERNAL_SERVER_ERROR;
        let body = "<html><body>sensitive raw response stacktrace with secrets</body></html>";
        let err = classify_device_poll_failure(status, body).unwrap_err();
        assert!(matches!(err, AppError::BadRequest(_)));
        let msg = err.to_string();
        assert!(msg.contains("500"));
        assert!(!msg.contains("sensitive"));
        assert!(!msg.contains("secrets"));
        assert!(!msg.contains("stacktrace"));
    }

    #[test]
    fn parse_additional_scopes_none_and_empty() {
        assert!(parse_additional_scopes(None).unwrap().is_empty());
        assert!(parse_additional_scopes(Some("")).unwrap().is_empty());
        assert!(parse_additional_scopes(Some("   ")).unwrap().is_empty());
        assert!(parse_additional_scopes(Some(", ,")).unwrap().is_empty());
    }

    #[test]
    fn parse_additional_scopes_splits_comma_and_whitespace() {
        let scopes = parse_additional_scopes(Some(
            "contact:contact.base:readonly, contact:department.base:readonly attendance:record:read",
        ))
        .unwrap();
        assert_eq!(
            scopes,
            vec![
                "contact:contact.base:readonly".to_string(),
                "contact:department.base:readonly".to_string(),
                "attendance:record:read".to_string(),
            ]
        );
    }

    #[test]
    fn parse_additional_scopes_accepts_google_style_urls() {
        let scopes =
            parse_additional_scopes(Some("https://www.googleapis.com/auth/drive.readonly"))
                .unwrap();
        assert_eq!(scopes.len(), 1);
        assert_eq!(scopes[0], "https://www.googleapis.com/auth/drive.readonly");
    }

    #[test]
    fn parse_additional_scopes_rejects_invalid_chars() {
        let err = parse_additional_scopes(Some("ok,bad<scope>")).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("invalid characters"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn parse_additional_scopes_accepts_large_scope_sets() {
        let many = (0..100)
            .map(|i| format!("scope{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let scopes = parse_additional_scopes(Some(&many)).unwrap();
        assert_eq!(scopes.len(), 100);
        assert_eq!(scopes.first().unwrap(), "scope0");
        assert_eq!(scopes.last().unwrap(), "scope99");
        assert_eq!(
            resolve_scope_param(None, &[], Some(&scopes)),
            Some(scopes.join(" "))
        );
        assert_eq!(
            resolve_scope_param(None, &scopes, None),
            Some(scopes.join(" "))
        );
        assert!(parse_additional_scopes(Some(&format!("{many},bad<scope>"))).is_err());
        assert!(parse_additional_scopes(Some(&format!("{many},{}", "a".repeat(257)))).is_err());
    }

    #[test]
    fn parse_additional_scopes_bounds_raw_input_size() {
        let at_limit = "a ".repeat(super::MAX_SCOPE_INPUT_BYTES / 2);
        assert!(parse_additional_scopes(Some(&at_limit)).is_ok());
        let oversized = format!("{at_limit}a");
        let err = parse_additional_scopes(Some(&oversized)).unwrap_err();
        assert!(
            matches!(err, AppError::ValidationError(message) if message.contains("scope list exceeds"))
        );
        let padding = " ".repeat(super::MAX_SCOPE_INPUT_BYTES + 1);
        assert!(parse_additional_scopes(Some(&padding)).is_err());
    }

    #[test]
    fn parse_additional_scopes_rejects_overlong_scope() {
        let huge = "a".repeat(257);
        assert!(parse_additional_scopes(Some(&huge)).is_err());
    }

    #[test]
    fn resolve_scope_param_override_replaces_defaults() {
        // The picker sends a complete set that drops a default (`email`).
        let defaults = vec!["openid".to_string(), "email".to_string()];
        let override_set = vec!["openid".to_string(), "tweet.read".to_string()];
        let resolved = resolve_scope_param(Some(&defaults), &[], Some(&override_set));
        assert_eq!(resolved, Some("openid tweet.read".to_string()));
    }

    #[test]
    fn resolve_scope_param_empty_override_omits_param() {
        // User cleared every scope -> omit `scope` rather than emit empty.
        let defaults = vec!["openid".to_string()];
        let resolved = resolve_scope_param(Some(&defaults), &[], Some(&[]));
        assert_eq!(resolved, None);
    }

    #[test]
    fn resolve_scope_param_override_wins_over_additive() {
        // If both are somehow supplied, override takes precedence.
        let defaults = vec!["openid".to_string()];
        let additional = vec!["should_be_ignored".to_string()];
        let override_set = vec!["only".to_string(), "these".to_string()];
        let resolved = resolve_scope_param(Some(&defaults), &additional, Some(&override_set));
        assert_eq!(resolved, Some("only these".to_string()));
    }

    #[test]
    fn resolve_scope_param_no_override_no_additional_uses_defaults() {
        let defaults = vec!["openid".to_string(), "email".to_string()];
        assert_eq!(
            resolve_scope_param(Some(&defaults), &[], None),
            Some("openid email".to_string())
        );
        // Byte-identical pre-feature behavior: Some(vec![]) -> emit empty.
        assert_eq!(
            resolve_scope_param(Some(&vec![]), &[], None),
            Some(String::new())
        );
        // No defaults at all -> omit the param.
        assert_eq!(resolve_scope_param(None, &[], None), None);
    }

    #[test]
    fn resolve_scope_param_no_override_with_additional_merges() {
        let defaults = vec!["openid".to_string()];
        let additional = vec!["profile".to_string(), "openid".to_string()];
        // Merge + dedupe, defaults first.
        assert_eq!(
            resolve_scope_param(Some(&defaults), &additional, None),
            Some("openid profile".to_string())
        );
    }

    #[test]
    fn merge_scopes_preserves_defaults_and_appends_extras() {
        let defaults = vec!["openid".to_string(), "email".to_string()];
        let extras = vec![
            "profile".to_string(),
            "email".to_string(), // duplicate
            "offline_access".to_string(),
        ];
        let merged = merge_scopes(Some(&defaults), &extras);
        assert_eq!(
            merged,
            vec![
                "openid".to_string(),
                "email".to_string(),
                "profile".to_string(),
                "offline_access".to_string(),
            ]
        );
    }

    #[test]
    fn merge_scopes_handles_no_defaults() {
        let extras = vec!["scope-a".to_string(), "scope-b".to_string()];
        let merged = merge_scopes(None, &extras);
        assert_eq!(merged, extras);
    }

    #[test]
    fn merge_scopes_handles_no_extras() {
        let defaults = vec!["openid".to_string()];
        let merged = merge_scopes(Some(&defaults), &[]);
        assert_eq!(merged, defaults);
    }

    #[test]
    fn ensure_additional_scopes_supported_allows_oauth2() {
        let provider = make_provider("oauth2");
        assert!(ensure_additional_scopes_supported(&provider, &["scope-a".to_string()]).is_ok());
    }

    #[test]
    fn ensure_additional_scopes_supported_allows_rfc8628_device_code() {
        let mut provider = make_provider("device_code");
        provider.device_code_format = "rfc8628".to_string();
        assert!(ensure_additional_scopes_supported(&provider, &["scope-a".to_string()]).is_ok());
    }

    #[test]
    fn ensure_additional_scopes_supported_rejects_openai_device_code() {
        let mut provider = make_provider("device_code");
        provider.device_code_format = "openai".to_string();
        let err = ensure_additional_scopes_supported(&provider, &["foo".to_string()])
            .expect_err("openai device_code must reject additional scopes");
        let msg = err.to_string();
        assert!(
            msg.contains("does not accept additional OAuth scopes"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn ensure_additional_scopes_supported_allows_empty_even_for_openai() {
        // Backwards-compatible: never fail when no extras were provided, even
        // on providers that otherwise reject scope forwarding.
        let mut provider = make_provider("device_code");
        provider.device_code_format = "openai".to_string();
        assert!(ensure_additional_scopes_supported(&provider, &[]).is_ok());
    }

    #[test]
    fn ensure_additional_scopes_supported_rejects_api_key_provider() {
        let provider = make_provider("api_key");
        let err = ensure_additional_scopes_supported(&provider, &["foo".to_string()])
            .expect_err("api_key providers must reject scopes");
        let msg = err.to_string();
        assert!(
            msg.contains("does not support OAuth scopes"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn summary_uses_provider_type_and_preserves_metadata() {
        let provider = make_provider("telegram_widget");
        let token = make_token("telegram_identity");

        let summary = build_user_token_summary(&token, Some(&provider));

        assert_eq!(summary.provider_type, "telegram_widget");
        assert_eq!(summary.token_type, "telegram_identity");
        assert_eq!(
            summary
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("username")),
            Some(&"nyx_user".to_string())
        );
    }

    #[test]
    fn summary_falls_back_to_token_type_when_provider_is_missing() {
        let token = make_token("api_key");

        let summary = build_user_token_summary(&token, None);

        assert_eq!(summary.provider_type, "api_key");
        assert_eq!(summary.provider_name, "Unknown");
        assert_eq!(summary.provider_slug, "unknown");
    }

    #[test]
    fn telegram_identity_metadata_omits_missing_optional_fields() {
        let data = TelegramLoginData {
            id: 12345,
            first_name: "Nyx".to_string(),
            last_name: None,
            username: None,
            photo_url: None,
            auth_date: Utc::now().timestamp(),
            hash: "hash".to_string(),
        };

        let metadata = build_telegram_identity_metadata(&data);

        assert_eq!(metadata.get("telegram_user_id"), Some(&"12345".to_string()));
        assert_eq!(metadata.get("first_name"), Some(&"Nyx".to_string()));
        assert!(!metadata.contains_key("last_name"));
        assert!(!metadata.contains_key("username"));
        assert!(!metadata.contains_key("photo_url"));
    }

    #[test]
    fn telegram_identity_update_replaces_metadata_document() {
        let mut metadata = HashMap::new();
        metadata.insert("telegram_user_id".to_string(), "12345".to_string());
        metadata.insert("first_name".to_string(), "Nyx".to_string());

        let update = build_telegram_identity_update_doc(&metadata, Utc::now()).expect("update doc");

        assert_eq!(update.get_str("status").unwrap(), "active");
        assert_eq!(update.get("error_message"), Some(&Bson::Null));
        assert!(update.get("metadata.username").is_none());
        assert_eq!(
            update
                .get_document("metadata")
                .unwrap()
                .get_str("first_name")
                .unwrap(),
            "Nyx"
        );
    }

    #[test]
    fn normalize_telegram_bot_api_key_trims_surrounding_whitespace() {
        let normalized = normalize_telegram_bot_api_key(" 123456:ABC-DEF123 \n")
            .expect("token should normalize");

        assert_eq!(normalized, "123456:ABC-DEF123");
    }

    #[test]
    fn normalize_telegram_bot_api_key_rejects_whitespace_and_path_breakers() {
        let whitespace = normalize_telegram_bot_api_key("123456:ABC DEF")
            .expect_err("whitespace should be rejected");
        assert!(whitespace.to_string().contains("whitespace"));

        let slash =
            normalize_telegram_bot_api_key("123456:ABC/DEF").expect_err("slash should be rejected");
        assert!(slash.to_string().contains("invalid characters"));

        let percent = normalize_telegram_bot_api_key("123456:ABC%2FDEF")
            .expect_err("percent-encoded slash should be rejected");
        assert!(percent.to_string().contains("invalid characters"));
    }

    // ───────────────────────────────────────────────────────────────────
    // refresh_user_api_key_in_place tests (multi-connection refresh path)
    // ───────────────────────────────────────────────────────────────────

    use super::{Duration, PROVIDER_CONFIGS};
    use crate::models::user_api_key::{COLLECTION_NAME as USER_API_KEYS, UserApiKey};
    use crate::test_utils::{connect_test_database, test_encryption_keys};
    use mongodb::bson::doc;
    use uuid::Uuid;

    #[tokio::test]
    async fn notion_oauth_callback_contract_and_optional_response_fields() {
        crate::test_utils::init_test_audit_chain_hmac_key();
        use wiremock::matchers::{body_json, header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let db = connect_test_database("notion_callback_contract")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        crate::services::provider_service::seed_default_providers(&db, &enc)
            .await
            .unwrap();
        let mut provider = db
            .collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .find_one(doc! { "slug": "notion" })
            .await
            .unwrap()
            .unwrap();
        let server = MockServer::start().await;
        provider.token_url = Some(format!("{}/v1/oauth/token", server.uri()));
        provider.client_id_encrypted =
            Some(fixtures::provider(&provider.id, "client_id_encrypted", b"client-id").await);
        provider.client_secret_encrypted = Some(
            fixtures::provider(&provider.id, "client_secret_encrypted", b"client-secret").await,
        );
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .replace_one(doc! { "_id": &provider.id }, &provider)
            .await
            .unwrap();

        let fixtures = [
            include_str!("../../test-fixtures/oauth/notion-token-minimal.json"),
            include_str!("../../test-fixtures/oauth/notion-token-refresh.json"),
        ];
        for (index, fixture) in fixtures.iter().enumerate() {
            for multi_connection in [false, true] {
                server.reset().await;
                let key = insert_pending_user_api_key(&db, &provider.id, None, None).await;
                db.collection::<UserApiKey>(USER_API_KEYS).update_one(doc! { "_id": &key.id }, doc! {
                    "$set": { "refresh_token_encrypted": bson::Bson::Null, "token_scopes": bson::Bson::Null, "expires_at": bson::Bson::Null }
                }).await.unwrap();
                let connection = if multi_connection {
                    key.connection_id.as_deref()
                } else {
                    None
                };
                let result = super::initiate_oauth_connect(
                    &db,
                    &enc,
                    "https://nyxid.example",
                    &key.user_id,
                    &provider.id,
                    None,
                    None,
                    &[],
                    None,
                    connection,
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();
                let url = reqwest::Url::parse(&result.authorization_url).unwrap();
                let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
                assert!(!query.contains_key("scope"));
                assert!(!query.contains_key("code_challenge"));
                assert_eq!(query["owner"], "user");
                Mock::given(method("POST"))
                    .and(path("/v1/oauth/token"))
                    .and(header("content-type", "application/json"))
                    .and(header("accept", "application/json"))
                    .and(header("notion-version", "2022-06-28"))
                    .and(header(
                        "authorization",
                        "Basic Y2xpZW50LWlkOmNsaWVudC1zZWNyZXQ=",
                    ))
                    .and(body_json(serde_json::json!({
                        "grant_type": "authorization_code", "code": "notion-code",
                        "redirect_uri": "https://nyxid.example/api/v1/providers/callback"
                    })))
                    .respond_with(
                        ResponseTemplate::new(200).set_body_raw(*fixture, "application/json"),
                    )
                    .expect(1)
                    .mount(&server)
                    .await;
                let outcome = super::handle_oauth_callback(
                    &db,
                    &enc,
                    "https://nyxid.example",
                    &provider.id,
                    "notion-code",
                    &query["state"],
                )
                .await
                .unwrap();
                assert_eq!(outcome.connection_id.as_deref(), connection);
                let (access, refresh, expires, scopes) = if multi_connection {
                    let saved = db
                        .collection::<UserApiKey>(USER_API_KEYS)
                        .find_one(doc! { "_id": &key.id })
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(saved.status, "active");
                    let observation = saved.oauth_app_observation.as_ref().unwrap();
                    assert_eq!(observation.source, "platform");
                    assert_eq!(observation.credential_epoch, saved.credential_epoch);
                    assert_eq!(Some(observation.observed_at), saved.last_authorized_at);
                    let record =
                        crate::services::credential_record_service::CredentialRecord::key(&saved);
                    let access = record
                        .decrypt(
                            &enc,
                            "access_token_encrypted",
                            saved.access_token_encrypted.as_deref().unwrap(),
                        )
                        .await
                        .unwrap();
                    let refresh = match saved.refresh_token_encrypted.as_deref() {
                        Some(value) => Some(
                            record
                                .decrypt(&enc, "refresh_token_encrypted", value)
                                .await
                                .unwrap(),
                        ),
                        None => None,
                    };
                    (access, refresh, saved.expires_at, saved.token_scopes)
                } else {
                    let saved = db
                        .collection::<UserProviderToken>(super::COLLECTION_NAME)
                        .find_one(
                            doc! { "user_id": &key.user_id, "provider_config_id": &provider.id },
                        )
                        .await
                        .unwrap()
                        .unwrap();
                    let record =
                        crate::services::credential_record_service::CredentialRecord::token(&saved);
                    let access = record
                        .decrypt(
                            &enc,
                            "access_token_encrypted",
                            saved.access_token_encrypted.as_deref().unwrap(),
                        )
                        .await
                        .unwrap();
                    let refresh = match saved.refresh_token_encrypted.as_deref() {
                        Some(value) => Some(
                            record
                                .decrypt(&enc, "refresh_token_encrypted", value)
                                .await
                                .unwrap(),
                        ),
                        None => None,
                    };
                    (access, refresh, saved.expires_at, saved.token_scopes)
                };
                assert_eq!(access.as_slice(), b"notion-access");
                assert!(expires.is_none(), "never invent a Notion token lifetime");
                assert!(scopes.is_none());
                if index == 0 {
                    assert!(refresh.is_none());
                } else {
                    assert_eq!(refresh.as_ref().unwrap().as_slice(), b"notion-refresh");
                }
                server.verify().await;
            }
        }
        for (additional, scope_override) in [
            (vec!["unsupported".to_string()], None),
            (vec![], Some(vec!["unsupported".to_string()])),
        ] {
            let err = super::initiate_oauth_connect(
                &db,
                &enc,
                "https://nyxid.example",
                "scope-test-user",
                &provider.id,
                None,
                None,
                &additional,
                scope_override.as_deref(),
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap_err();
            assert!(matches!(err, AppError::ValidationError(_)));
        }
    }

    #[tokio::test]
    async fn cloud_oauth_connect_and_refresh_use_seeded_protocols() {
        crate::test_utils::init_test_audit_chain_hmac_key();
        use crate::services::provider_service;
        use base64::Engine;
        use sha2::{Digest, Sha256};
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let db = connect_test_database("cloud_oauth_protocols")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        provider_service::seed_default_providers(&db, &enc)
            .await
            .unwrap();
        let server = MockServer::start().await;

        for slug in ["cloudflare", "supabase-management", "railway", "stripe"] {
            server.reset().await;
            let mut provider = provider_service::get_provider_by_slug(&db, slug)
                .await
                .unwrap();
            provider.token_url = Some(format!("{}/token", server.uri()));
            provider.client_id_encrypted =
                Some(fixtures::provider(&provider.id, "client_id_encrypted", b"client-id").await);
            provider.client_secret_encrypted = Some(
                fixtures::provider(&provider.id, "client_secret_encrypted", b"client-secret").await,
            );
            db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
                .replace_one(doc! { "_id": &provider.id }, &provider)
                .await
                .unwrap();

            for byo in [false, true] {
                server.reset().await;
                let key = insert_pending_user_api_key(
                    &db,
                    &provider.id,
                    byo.then_some("byo-client"),
                    byo.then_some("byo-secret"),
                )
                .await;
                let result = super::initiate_oauth_connect(
                    &db,
                    &enc,
                    "https://nyxid.example",
                    &key.user_id,
                    &provider.id,
                    None,
                    None,
                    &[],
                    None,
                    key.connection_id.as_deref(),
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();
                let url = reqwest::Url::parse(&result.authorization_url).unwrap();
                let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
                assert_eq!(
                    query["client_id"],
                    if byo { "byo-client" } else { "client-id" }
                );
                assert_eq!(
                    query["redirect_uri"],
                    "https://nyxid.example/api/v1/providers/callback"
                );
                if slug == "stripe" {
                    assert!(!query.contains_key("code_challenge"));
                    assert!(!query.contains_key("response_type"));
                } else {
                    assert_eq!(query["code_challenge_method"], "S256");
                }
                if matches!(slug, "supabase-management" | "stripe") {
                    assert!(!query.contains_key("scope"));
                    assert!(
                        super::ensure_additional_scopes_supported(&provider, &["all".into()])
                            .is_err()
                    );
                } else {
                    assert!(
                        query["scope"]
                            .split_whitespace()
                            .any(|s| s == "offline_access")
                    );
                }
                if slug == "railway" {
                    assert_eq!(query["prompt"], "consent");
                    assert!(
                        query["scope"]
                            .split_whitespace()
                            .any(|s| s == "project:viewer")
                    );
                    assert!(
                        !query["scope"]
                            .split_whitespace()
                            .any(|s| s.ends_with(":member") || s.ends_with(":admin"))
                    );
                }

                let basic = if slug == "stripe" {
                    if byo {
                        "Basic YnlvLXNlY3JldDo="
                    } else {
                        "Basic Y2xpZW50LXNlY3JldDo="
                    }
                } else if byo {
                    "Basic YnlvLWNsaWVudDpieW8tc2VjcmV0"
                } else {
                    "Basic Y2xpZW50LWlkOmNsaWVudC1zZWNyZXQ="
                };
                Mock::given(method("POST"))
                    .and(path("/token"))
                    .and(header("authorization", basic))
                    .and(header("content-type", "application/x-www-form-urlencoded"))
                    .respond_with(ResponseTemplate::new(200).set_body_json({
                        let mut payload = serde_json::json!({"access_token": "connected-access", "refresh_token": "connected-refresh"});
                        if slug != "stripe" { payload["expires_in"] = serde_json::json!(3600); }
                        payload
                    }))
                    .expect(1)
                    .mount(&server)
                    .await;
                super::handle_oauth_callback(
                    &db,
                    &enc,
                    "https://nyxid.example",
                    &provider.id,
                    "cloud-code",
                    &query["state"],
                )
                .await
                .unwrap();
                let request = &server.received_requests().await.unwrap()[0];
                let form: HashMap<_, _> = url::form_urlencoded::parse(&request.body)
                    .into_owned()
                    .collect();
                assert_eq!(form["grant_type"], "authorization_code");
                assert_eq!(form["code"], "cloud-code");
                if slug == "stripe" {
                    assert!(!form.contains_key("redirect_uri"));
                    assert!(!form.contains_key("code_verifier"));
                    assert!(!form.contains_key("client_id"));
                } else {
                    assert_eq!(form["redirect_uri"], query["redirect_uri"]);
                    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
                        .encode(Sha256::digest(form["code_verifier"].as_bytes()));
                    assert_eq!(challenge, query["code_challenge"]);
                }
                assert!(!form.contains_key("client_secret"));

                let connected = db
                    .collection::<UserApiKey>(USER_API_KEYS)
                    .find_one(doc! { "_id": &key.id })
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(connected.status, "active");
                assert!(connected.expires_at.is_some());
                assert_eq!(
                    crate::services::credential_record_service::CredentialRecord::key(&connected)
                        .decrypt(
                            &enc,
                            "access_token_encrypted",
                            connected.access_token_encrypted.as_ref().unwrap()
                        )
                        .await
                        .unwrap()
                        .to_vec(),
                    b"connected-access"
                );
                server.reset().await;
                Mock::given(method("POST"))
                    .and(path("/token"))
                    .and(header("authorization", basic))
                    .and(header("content-type", "application/x-www-form-urlencoded"))
                    .respond_with(ResponseTemplate::new(200).set_body_json({
                        let mut payload = serde_json::json!({"access_token": "refreshed-access", "refresh_token": "rotated-refresh"});
                        if slug != "stripe" { payload["expires_in"] = serde_json::json!(3600); }
                        payload
                    }))
                    .expect(1)
                    .mount(&server)
                    .await;
                let refreshed = super::refresh_user_api_key_in_place(&db, &enc, &connected, None)
                    .await
                    .unwrap();
                assert_eq!(
                    crate::services::credential_record_service::CredentialRecord::key(&refreshed)
                        .decrypt(
                            &enc,
                            "refresh_token_encrypted",
                            refreshed.refresh_token_encrypted.as_ref().unwrap()
                        )
                        .await
                        .unwrap()
                        .to_vec(),
                    b"rotated-refresh"
                );
                assert_eq!(refreshed.credential_epoch, connected.credential_epoch);
                assert!(refreshed.expires_at.is_some());
                let request = &server.received_requests().await.unwrap()[0];
                let form: HashMap<_, _> = url::form_urlencoded::parse(&request.body)
                    .into_owned()
                    .collect();
                assert_eq!(form["grant_type"], "refresh_token");
                assert_eq!(form["refresh_token"], "connected-refresh");
                assert!(!form.contains_key("client_secret"));
                if slug == "railway" {
                    let admin = super::initiate_oauth_connect(
                        &db,
                        &enc,
                        "https://nyxid.example",
                        &key.user_id,
                        &provider.id,
                        None,
                        None,
                        &["workspace:admin".into()],
                        None,
                        key.connection_id.as_deref(),
                        None,
                        None,
                        None,
                    )
                    .await;
                    if byo {
                        let url = reqwest::Url::parse(&admin.unwrap().authorization_url).unwrap();
                        let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
                        assert!(
                            query["scope"]
                                .split_whitespace()
                                .any(|s| s == "workspace:admin")
                        );
                    } else {
                        assert!(matches!(admin, Err(AppError::ValidationError(_))));
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn oauth_refresh_contracts_cover_both_stores_and_legacy_encodings() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let db = connect_test_database("oauth_refresh_contracts")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        let server = MockServer::start().await;
        for (slug, encoding, basic) in [
            ("notion", "json", true),
            ("stripe", "form", true),
            ("lark", "json", false),
            ("feishu", "json", false),
            ("ordinary", "form", false),
            ("ordinary-basic", "form", true),
            ("resource-form", "form", false),
            ("resource-json", "json", true),
            ("resource-public", "form", false),
        ] {
            server.reset().await;
            let mut provider = make_test_provider(
                &Uuid::new_v4().to_string(),
                &format!("{}/token", server.uri()),
                Some(b"client-id"),
                if slug == "resource-public" {
                    None
                } else {
                    Some(b"client-secret")
                },
            )
            .await;
            provider.slug = slug.into();
            if slug.starts_with("resource-") {
                provider.oauth_resource = Some("https://aspire-mcp.aspireapp.com/mcp".into());
                provider.token_request_encoding = Some(encoding.into());
                if slug == "resource-public" {
                    provider.token_endpoint_auth_method = "none".into();
                    provider.supports_pkce = true;
                }
            }
            provider.authorization_nonce_required = true;
            if slug == "stripe" {
                provider.authorization_url =
                    Some("https://marketplace.stripe.com/oauth/v2/authorize".into());
            }
            if basic {
                provider.token_endpoint_auth_method = "client_secret_basic".into();
            }
            if slug == "notion" {
                provider.token_request_encoding = Some("json".into());
                provider
                    .oauth_request_headers
                    .insert("Notion-Version".into(), "2022-06-28".into());
            }
            // Round-trip a pre-field BSON document for the legacy providers.
            let mut document = bson::to_document(&provider).unwrap();
            if slug != "notion" && !slug.starts_with("resource-") {
                document.remove("token_request_encoding");
                document.remove("oauth_request_headers");
                document.remove("supports_oauth_scopes");
            }
            db.collection::<bson::Document>(PROVIDER_CONFIGS)
                .insert_one(document)
                .await
                .unwrap();
            Mock::given(method("POST"))
                .and(path("/token"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "access_token": "rotated-access", "refresh_token": "rotated-refresh"
                })))
                .expect(2)
                .mount(&server)
                .await;
            let key = insert_pending_user_api_key(&db, &provider.id, None, None).await;
            db.collection::<UserApiKey>(USER_API_KEYS)
                .update_one(
                    doc! { "_id": &key.id },
                    doc! { "$set": { "expires_at": bson::Bson::Null } },
                )
                .await
                .unwrap();
            let key = db
                .collection::<UserApiKey>(USER_API_KEYS)
                .find_one(doc! { "_id": &key.id })
                .await
                .unwrap()
                .unwrap();
            let refreshed = super::refresh_user_api_key_in_place(&db, &enc, &key, None)
                .await
                .unwrap();
            assert_eq!(
                crate::services::credential_record_service::CredentialRecord::key(&refreshed)
                    .decrypt(
                        &enc,
                        "access_token_encrypted",
                        refreshed.access_token_encrypted.as_ref().unwrap()
                    )
                    .await
                    .unwrap()
                    .to_vec(),
                b"rotated-access"
            );
            assert_eq!(
                crate::services::credential_record_service::CredentialRecord::key(&refreshed)
                    .decrypt(
                        &enc,
                        "refresh_token_encrypted",
                        refreshed.refresh_token_encrypted.as_ref().unwrap()
                    )
                    .await
                    .unwrap()
                    .to_vec(),
                b"rotated-refresh"
            );
            assert_eq!(refreshed.expires_at.is_some(), slug == "stripe");
            assert_eq!(refreshed.credential_epoch, key.credential_epoch);

            let mut legacy = make_oauth_token(
                &Uuid::new_v4().to_string(),
                &provider.id,
                "old-access",
                "active",
                None,
            )
            .await;
            legacy.refresh_token_encrypted = Some(
                fixtures::token(
                    &legacy.id,
                    &legacy.user_id,
                    "refresh_token_encrypted",
                    b"stored-refresh-token",
                )
                .await,
            );
            insert_test_token(&db, &legacy).await;
            assert_eq!(
                oauth_flow::refresh_oauth_token(&db, &enc, &legacy)
                    .await
                    .unwrap()
                    .as_str(),
                "rotated-access"
            );
            let saved = db
                .collection::<UserProviderToken>(super::COLLECTION_NAME)
                .find_one(doc! { "_id": &legacy.id })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                crate::services::credential_record_service::CredentialRecord::token(&saved)
                    .decrypt(
                        &enc,
                        "refresh_token_encrypted",
                        saved.refresh_token_encrypted.as_ref().unwrap()
                    )
                    .await
                    .unwrap()
                    .to_vec(),
                b"rotated-refresh"
            );
            assert_eq!(saved.expires_at.is_some(), slug == "stripe");

            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 2);
            for (index, request) in requests.into_iter().enumerate() {
                assert_eq!(request.headers["accept"], "application/json");
                if slug == "notion" {
                    assert_eq!(request.headers["notion-version"], "2022-06-28");
                } else {
                    assert!(!request.headers.contains_key("notion-version"));
                }
                if basic {
                    assert_eq!(
                        request.headers["authorization"],
                        if slug == "stripe" {
                            "Basic Y2xpZW50LXNlY3JldDo="
                        } else {
                            "Basic Y2xpZW50LWlkOmNsaWVudC1zZWNyZXQ="
                        }
                    );
                } else {
                    assert!(!request.headers.contains_key("authorization"));
                }
                let mut expected = serde_json::json!({ "grant_type": "refresh_token", "refresh_token": "stored-refresh-token" });
                if !basic {
                    expected["client_id"] = "client-id".into();
                    if slug != "resource-public" {
                        expected["client_secret"] = "client-secret".into();
                    }
                }
                if slug.starts_with("resource-") {
                    expected["resource"] = "https://aspire-mcp.aspireapp.com/mcp".into();
                }
                if encoding == "json" && (index == 0 || matches!(slug, "notion" | "resource-json"))
                {
                    assert_eq!(request.headers["content-type"], "application/json");
                    assert_eq!(request.body_json::<serde_json::Value>().unwrap(), expected);
                } else {
                    assert_eq!(
                        request.headers["content-type"],
                        "application/x-www-form-urlencoded"
                    );
                    let form: HashMap<String, String> = url::form_urlencoded::parse(&request.body)
                        .into_owned()
                        .collect();
                    assert_eq!(serde_json::to_value(form).unwrap(), expected);
                }
            }
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn oauth_legacy_refresh_requires_explicit_encoding_opt_in_for_lark_variants() {
        use crate::services::provider_service::{self, ProviderUpdateInput};
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let db = connect_test_database("oauth_legacy_wire_format")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        provider_service::seed_default_providers(&db, &enc)
            .await
            .unwrap();
        let server = MockServer::start().await;
        for source in ["seed-lark", "seed-feishu", "custom-lark-url", "named-lark"] {
            let mut provider = if source.starts_with("seed-") {
                provider_service::get_provider_by_slug(&db, source.trim_start_matches("seed-"))
                    .await
                    .unwrap()
            } else {
                let mut provider = make_test_provider(
                    &Uuid::new_v4().to_string(),
                    "https://example.com/token",
                    None,
                    None,
                )
                .await;
                provider.slug = if source == "named-lark" {
                    "lark"
                } else {
                    "custom-lark-url"
                }
                .into();
                provider
            };
            if source.starts_with("seed-") {
                assert!(
                    provider
                        .token_url
                        .as_ref()
                        .unwrap()
                        .contains("/open-apis/authen/v2/oauth/token")
                );
            }
            provider.token_url = Some(if source == "custom-lark-url" {
                format!(
                    "{}/open-apis/authen/v2/oauth/token?upstream=open.larksuite.com",
                    server.uri()
                )
            } else {
                format!("{}/token", server.uri())
            });
            provider.credential_mode = "admin".into();
            provider.client_id_encrypted =
                Some(fixtures::provider(&provider.id, "client_id_encrypted", b"client-id").await);
            provider.client_secret_encrypted = Some(
                fixtures::provider(&provider.id, "client_secret_encrypted", b"client-secret").await,
            );
            let mut document = bson::to_document(&provider).unwrap();
            document.remove("token_request_encoding");
            db.collection::<bson::Document>(PROVIDER_CONFIGS)
                .replace_one(doc! { "_id": &provider.id }, document)
                .upsert(true)
                .await
                .unwrap();
            for explicit in [None, Some("json"), Some("form")] {
                server.reset().await;
                if let Some(encoding) = explicit {
                    provider_service::update_provider(
                        &db,
                        &enc,
                        &provider.id,
                        ProviderUpdateInput {
                            token_request_encoding: Some(encoding.into()),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap();
                }
                Mock::given(method("POST"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        "access_token": "rotated-access", "refresh_token": "rotated-refresh"
                    })))
                    .expect(1)
                    .mount(&server)
                    .await;
                let mut token = make_oauth_token(
                    &Uuid::new_v4().to_string(),
                    &provider.id,
                    "old-access",
                    "active",
                    None,
                )
                .await;
                token.refresh_token_encrypted = Some(
                    fixtures::token(
                        &token.id,
                        &token.user_id,
                        "refresh_token_encrypted",
                        b"stored-refresh",
                    )
                    .await,
                );
                insert_test_token(&db, &token).await;
                assert_eq!(
                    oauth_flow::refresh_oauth_token(&db, &enc, &token)
                        .await
                        .unwrap()
                        .as_str(),
                    "rotated-access"
                );
                let requests = server.received_requests().await.unwrap();
                assert_eq!(requests.len(), 1, "{source}: {explicit:?}");
                let request = &requests[0];
                let params = if explicit == Some("json") {
                    assert_eq!(
                        request.headers["content-type"], "application/json",
                        "{source}"
                    );
                    request.body_json::<serde_json::Value>().unwrap()
                } else {
                    assert_eq!(
                        request.headers["content-type"], "application/x-www-form-urlencoded",
                        "{source}: {explicit:?}"
                    );
                    serde_json::to_value(
                        url::form_urlencoded::parse(&request.body)
                            .into_owned()
                            .collect::<HashMap<_, _>>(),
                    )
                    .unwrap()
                };
                assert_eq!(
                    params,
                    serde_json::json!({
                        "grant_type": "refresh_token", "refresh_token": "stored-refresh",
                        "client_id": "client-id", "client_secret": "client-secret"
                    })
                );
                server.verify().await;
            }
        }
    }

    #[tokio::test]
    async fn notion_oauth_catalog_publishes_concrete_operations() {
        use crate::models::downstream_service::{COLLECTION_NAME as SERVICES, DownstreamService};
        use crate::models::user_endpoint::{COLLECTION_NAME as ENDPOINTS, UserEndpoint};
        use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
        use crate::services::{catalog_spec_sync, mcp_service, provider_service};
        let db = connect_test_database("notion_mcp_catalog")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        provider_service::seed_default_providers(&db, &enc)
            .await
            .unwrap();
        provider_service::seed_default_services(&db, &enc)
            .await
            .unwrap();
        let catalog = db
            .collection::<DownstreamService>(SERVICES)
            .find_one(doc! { "slug": "api-notion" })
            .await
            .unwrap()
            .unwrap();
        assert!(
            catalog
                .openapi_spec_url
                .as_deref()
                .unwrap()
                .ends_with("/api/v1/catalog-specs/notion/openapi.json")
        );
        let provider_id = catalog.provider_config_id.as_deref().unwrap();
        let key = insert_pending_user_api_key(&db, provider_id, None, None).await;
        let endpoint = crate::test_utils::test_user_endpoint(
            &Uuid::new_v4().to_string(),
            &key.user_id,
            "Notion",
            &catalog.base_url,
            None,
            Some(&catalog.id),
        );
        let mut service = crate::test_utils::test_user_service(
            &Uuid::new_v4().to_string(),
            &key.user_id,
            "my-notion",
            &endpoint.id,
            Some(&catalog.id),
            None,
        );
        service.api_key_id = Some(key.id.clone());
        service.auth_method = "bearer".into();
        service.auth_key_name = "Authorization".into();
        db.collection::<UserEndpoint>(ENDPOINTS)
            .insert_one(&endpoint)
            .await
            .unwrap();
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(&service)
            .await
            .unwrap();
        let manager = crate::services::node_ws_manager::NodeWsManager::new(30, 100);
        let before = mcp_service::load_operation_catalog(
            &db,
            &manager,
            &key.user_id,
            mcp_service::NodeScope::Unrestricted,
            mcp_service::ServiceScope::Unrestricted,
        )
        .await
        .unwrap();
        assert!(
            !before
                .services
                .iter()
                .any(|entry| entry.service_slug == "my-notion")
        );
        crate::test_utils::init_test_audit_chain_hmac_key();
        catalog_spec_sync::sync_seeded_service_endpoints(&db)
            .await
            .unwrap();
        let mut ids = Vec::new();
        for _ in 0..2 {
            let operations = mcp_service::load_operation_catalog(
                &db,
                &manager,
                &key.user_id,
                mcp_service::NodeScope::Unrestricted,
                mcp_service::ServiceScope::Unrestricted,
            )
            .await
            .unwrap();
            let notion = operations
                .services
                .iter()
                .find(|entry| entry.service_slug == "my-notion")
                .expect("Notion must be published in MCP");
            assert!(!notion.is_generic_proxy);
            assert_eq!(notion.endpoints.len(), 13);
            let expected = [
                "notion_search",
                "notion_retrieve_page",
                "notion_create_page",
                "notion_update_page",
                "notion_retrieve_database",
                "notion_query_database",
                "notion_list_block_children",
                "notion_append_block_children",
                "notion_retrieve_user",
                "notion_list_users",
                "notion_retrieve_bot_user",
                "notion_list_comments",
                "notion_create_comment",
            ];
            for name in expected {
                assert!(
                    notion
                        .endpoints
                        .iter()
                        .any(|endpoint| endpoint.name == name),
                    "missing {name}"
                );
            }
            let current: Vec<_> = notion
                .endpoints
                .iter()
                .map(|endpoint| endpoint.endpoint_id.clone())
                .collect();
            if !ids.is_empty() {
                assert_eq!(ids, current);
            }
            ids = current;
            crate::test_utils::init_test_audit_chain_hmac_key();
            catalog_spec_sync::sync_seeded_service_endpoints(&db)
                .await
                .unwrap();
        }
    }

    async fn spawn_token_server(
        response: serde_json::Value,
        status: axum::http::StatusCode,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let app = axum::Router::new().route(
            "/token",
            axum::routing::post(move || {
                let resp = response.clone();
                async move { (status, axum::Json(resp)) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}/token"), handle)
    }

    async fn spawn_counting_token_server(
        response: serde_json::Value,
    ) -> (
        String,
        tokio::task::JoinHandle<()>,
        Arc<AtomicUsize>,
        Arc<Notify>,
        Arc<Notify>,
    ) {
        let requests = Arc::new(AtomicUsize::new(0));
        let handler_requests = requests.clone();
        let request_started = Arc::new(Notify::new());
        let handler_request_started = request_started.clone();
        let release_response = Arc::new(Notify::new());
        let handler_release_response = release_response.clone();
        let app = axum::Router::new().route(
            "/token",
            axum::routing::post(move || {
                let response = response.clone();
                let requests = handler_requests.clone();
                let request_started = handler_request_started.clone();
                let release_response = handler_release_response.clone();
                async move {
                    requests.fetch_add(1, Ordering::SeqCst);
                    request_started.notify_one();
                    release_response.notified().await;
                    axum::Json(response)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (
            format!("http://{addr}/token"),
            handle,
            requests,
            request_started,
            release_response,
        )
    }

    #[tokio::test]
    async fn oauth_resource_hosted_authorize_callback_and_aspire_shared_scopes() {
        crate::test_utils::init_test_audit_chain_hmac_key();
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let db = connect_test_database("resource_callback")
            .await
            .expect("Mongo required");
        let enc = test_encryption_keys();
        let server = MockServer::start().await;
        let mut provider = make_test_provider(
            &Uuid::new_v4().to_string(),
            &format!("{}/token", server.uri()),
            Some(b"client-id"),
            None,
        )
        .await;
        provider.slug = "aspire".into();
        provider.supports_pkce = true;
        provider.token_endpoint_auth_method = "none".into();
        provider.authorization_url = Some(format!("{}/authorize?prompt=consent", server.uri()));
        provider.oauth_resource = Some("https://aspire-mcp.aspireapp.com/mcp".into());
        provider.default_scopes = Some(
            ["openid", "profile", "email", "offline_access"]
                .map(str::to_owned)
                .to_vec(),
        );
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        let result = super::initiate_oauth_connect(
            &db,
            &enc,
            "https://nyxid.example",
            "actor",
            &provider.id,
            None,
            None,
            &[],
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let url = url::Url::parse(&result.authorization_url).unwrap();
        let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(query["resource"], "https://aspire-mcp.aspireapp.com/mcp");
        assert_eq!(query["prompt"], "consent");
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(
            url.query_pairs()
                .filter(|(name, _)| name == "resource")
                .count(),
            1
        );
        let scopes: std::collections::HashSet<_> = query["scope"].split_whitespace().collect();
        assert_eq!(
            scopes,
            ["openid", "profile", "email", "offline_access"]
                .into_iter()
                .collect()
        );
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"access_token":"fixture","refresh_token":"fixture-refresh"}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        super::handle_oauth_callback(
            &db,
            &enc,
            "https://nyxid.example",
            &provider.id,
            "code",
            &query["state"],
        )
        .await
        .unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let params: HashMap<String, String> = url::form_urlencoded::parse(&requests[0].body)
            .into_owned()
            .collect();
        assert_eq!(params["resource"], query["resource"]);
        assert!(params.contains_key("code_verifier"));
        assert!(!params.contains_key("client_secret"));
        let before = db
            .collection::<OAuthState>(OAUTH_STATES)
            .count_documents(doc! {})
            .await
            .unwrap();
        assert!(
            super::initiate_oauth_connect(
                &db,
                &enc,
                "https://nyxid.example",
                "actor",
                &provider.id,
                None,
                None,
                &["payments.write".into()],
                None,
                None,
                None,
                None,
                None
            )
            .await
            .is_err()
        );
        assert_eq!(
            db.collection::<OAuthState>(OAUTH_STATES)
                .count_documents(doc! {})
                .await
                .unwrap(),
            before
        );
        db.collection::<bson::Document>(PROVIDER_CONFIGS)
            .update_one(
                doc! {"_id":&provider.id},
                doc! {"$set":{"oauth_resource":"https://example.com/#invalid"}},
            )
            .await
            .unwrap();
        assert!(
            super::initiate_oauth_connect(
                &db,
                &enc,
                "https://nyxid.example",
                "actor",
                &provider.id,
                None,
                None,
                &[],
                None,
                None,
                None,
                None,
                None
            )
            .await
            .is_err()
        );
        assert_eq!(
            db.collection::<OAuthState>(OAUTH_STATES)
                .count_documents(doc! {})
                .await
                .unwrap(),
            before
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn authorization_nonce_is_unique_persisted_and_independent_for_hosted_attempts() {
        use base64::Engine;
        let db = connect_test_database("auth_nonce_attempts")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        let mut provider = make_test_provider(
            &Uuid::new_v4().to_string(),
            "https://example.com/token",
            Some(b"client-id"),
            Some(b"client-secret"),
        )
        .await;
        provider.authorization_nonce_required = true;
        provider.authorization_url = Some("https://example.com/authorize?audience=api".into());
        provider.default_scopes = Some(vec!["hubstaff:read".into()]);
        provider.extra_auth_params = Some(HashMap::from([
            ("nonce".into(), "static-override".into()),
            ("state".into(), "state-override".into()),
            ("code_challenge".into(), "pkce-override".into()),
            ("client_id".into(), "client-override".into()),
        ]));
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        let key = insert_pending_user_api_key(&db, &provider.id, None, None).await;
        let link = Uuid::new_v4().to_string();
        let mut nonces = std::collections::HashSet::new();
        for chat in [false, true, true] {
            let result = super::initiate_oauth_connect(
                &db,
                &enc,
                "https://nyxid.example",
                &key.user_id,
                &provider.id,
                None,
                None,
                &[],
                None,
                key.connection_id.as_deref(),
                Some(&link),
                chat.then_some(crate::models::oauth_flow_kind::OAuthFlowKind::ChatConnect),
                None,
            )
            .await
            .unwrap();
            let url = url::Url::parse(&result.authorization_url).unwrap();
            let pairs: Vec<_> = url.query_pairs().into_owned().collect();
            let query: HashMap<_, _> = pairs.iter().cloned().collect();
            assert_eq!(pairs.iter().filter(|(key, _)| key == "nonce").count(), 1);
            let nonce = &query["nonce"];
            assert_eq!(nonce.len(), 43);
            assert_eq!(
                base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(nonce)
                    .unwrap()
                    .len(),
                32
            );
            assert!(
                nonces.insert(nonce.clone()),
                "each attempt must have a fresh nonce"
            );
            let saved = db
                .collection::<OAuthState>(OAUTH_STATES)
                .find_one(doc! { "_id": &query["state"] })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(saved.authorization_nonce.as_ref(), Some(nonce));
            assert_eq!(saved.connection_id, key.connection_id);
            assert_eq!(saved.connect_link_id.as_deref(), Some(link.as_str()));
            assert_eq!(saved.attempt_nonce, result.attempt_nonce);
            assert_ne!(nonce, &saved.id);
            assert_ne!(Some(nonce), saved.attempt_nonce.as_ref());
            let verifier = super::super::oauth_state_record_service::decrypt(
                &enc,
                &saved,
                "code_verifier",
                saved.code_verifier.as_deref().unwrap(),
            )
            .await
            .unwrap();
            assert_ne!(nonce.as_str(), verifier.as_str());
            assert_eq!(
                query["code_challenge"],
                oauth_flow::generate_code_challenge(&verifier)
            );
            assert_eq!(query["client_id"], "client-id");
            assert_eq!(query["scope"], "hubstaff:read");
            assert_eq!(query["audience"], "api");
            if chat {
                let current = db
                    .collection::<UserApiKey>(USER_API_KEYS)
                    .find_one(doc! { "_id": &key.id })
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(current.oauth_attempt_nonce, saved.attempt_nonce);
                assert_eq!(saved.id, format!("1cc_{}", saved.attempt_nonce.unwrap()));
                assert_eq!(current.status, "active");
            } else {
                assert!(result.attempt_nonce.is_none());
                assert!(Uuid::parse_str(&saved.id).is_ok());
            }
        }
    }

    #[tokio::test]
    async fn authorization_nonce_disabled_preserves_legacy_url_bytes_and_provider_parameters() {
        let db = connect_test_database("auth_nonce_disabled")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        for slug in ["google", "lark", "feishu", "stripe", "ifttt-mcp"] {
            for missing in [false, true] {
                let mut provider = make_test_provider(
                    &Uuid::new_v4().to_string(),
                    "https://example.com/token",
                    Some(b"client-id"),
                    Some(b"client-secret"),
                )
                .await;
                provider.slug = slug.into();
                provider.supports_pkce = slug != "stripe";
                provider.supports_oauth_scopes = slug != "stripe";
                provider.default_scopes = Some(vec![
                    if slug == "ifttt-mcp" { "mcp" } else { "email" }.into(),
                ]);
                if slug == "stripe" {
                    provider.authorization_url =
                        Some("https://marketplace.stripe.com/oauth/v2/authorize".into());
                }
                if matches!(slug, "lark" | "feishu") {
                    provider.client_id_param_name = Some("app_id".into());
                }
                let extra = if slug == "google" {
                    ("access_type", "offline")
                } else {
                    ("prompt", "consent")
                };
                provider.extra_auth_params = Some(HashMap::from([
                    (extra.0.into(), extra.1.into()),
                    ("nonce".into(), "blocked".into()),
                ]));
                if slug == "ifttt-mcp" {
                    provider
                        .extra_auth_params
                        .as_mut()
                        .unwrap()
                        .insert("resource".into(), "https://attacker.example".into());
                }
                let mut document = bson::to_document(&provider).unwrap();
                if missing {
                    document.remove("authorization_nonce_required");
                }
                db.collection::<bson::Document>(PROVIDER_CONFIGS)
                    .insert_one(document)
                    .await
                    .unwrap();
                let result = super::initiate_oauth_connect(
                    &db,
                    &enc,
                    "https://nyxid.example",
                    "actor",
                    &provider.id,
                    None,
                    None,
                    &[],
                    None,
                    None,
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();
                let url = url::Url::parse(&result.authorization_url).unwrap();
                let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
                assert!(!query.contains_key("nonce"));
                let saved = db
                    .collection::<OAuthState>(OAUTH_STATES)
                    .find_one(doc! { "_id": &query["state"] })
                    .await
                    .unwrap()
                    .unwrap();
                assert!(saved.authorization_nonce.is_none());
                let mut expected = format!(
                    "{}?{}=client-id&redirect_uri=https%3A%2F%2Fnyxid.example%2Fapi%2Fv1%2Fproviders%2Fcallback{}&state={}",
                    provider.authorization_url.as_deref().unwrap(),
                    oauth_flow::client_id_param_name(&provider),
                    if slug == "stripe" {
                        ""
                    } else {
                        "&response_type=code"
                    },
                    saved.id
                );
                if slug != "stripe" {
                    expected.push_str(if slug == "ifttt-mcp" {
                        "&scope=mcp"
                    } else {
                        "&scope=email"
                    });
                }
                if let Some(encrypted) = saved.code_verifier.as_deref() {
                    let verifier = super::super::oauth_state_record_service::decrypt(
                        &enc,
                        &saved,
                        "code_verifier",
                        encrypted,
                    )
                    .await
                    .unwrap();
                    expected.push_str(&format!(
                        "&code_challenge={}&code_challenge_method=S256",
                        oauth_flow::generate_code_challenge(&verifier)
                    ));
                }
                for (key, value) in provider.extra_auth_params.as_ref().unwrap() {
                    if key == "nonce" || (slug == "ifttt-mcp" && key == "resource") {
                        continue;
                    }
                    expected.push_str(&format!(
                        "&{}={}",
                        urlencoding::encode(key),
                        urlencoding::encode(value)
                    ));
                }
                if slug == "ifttt-mcp" {
                    expected.push_str(&format!(
                        "&resource={}",
                        urlencoding::encode(nyxid_service_adapters::ifttt_mcp::BASE_URL)
                    ));
                }
                assert_eq!(
                    result.authorization_url, expected,
                    "{slug}: missing={missing}"
                );
            }
        }
        // Keep the legacy builder's unconditional '?' even for pre-existing queries/fragments.
        for endpoint in [
            "https://example.com/authorize?nonce=legacy",
            "https://example.com/authorize#legacy",
        ] {
            let mut provider = make_test_provider(
                &Uuid::new_v4().to_string(),
                "https://example.com/token",
                Some(b"client-id"),
                Some(b"client-secret"),
            )
            .await;
            provider.authorization_url = Some(endpoint.into());
            provider.client_id_param_name = Some("nonce".into());
            db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
                .insert_one(&provider)
                .await
                .unwrap();
            let result = super::initiate_oauth_connect(
                &db,
                &enc,
                "https://nyxid.example",
                "actor",
                &provider.id,
                None,
                None,
                &[],
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
            assert!(
                result
                    .authorization_url
                    .starts_with(&format!("{endpoint}?nonce=client-id&redirect_uri="))
            );
        }
    }

    #[tokio::test]
    async fn authorization_nonce_conflicts_fail_before_state_or_chat_mutation() {
        let db = connect_test_database("auth_nonce_conflict")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        for (endpoint, param) in [
            ("https://example.com/authorize?nonce=static", None),
            ("https://example.com/authorize?%6e%6fnce=static", None),
            ("https://example.com/authorize#fragment", None),
            ("https://example.com/authorize", Some(" nonce ")),
        ] {
            let mut provider = make_test_provider(
                &Uuid::new_v4().to_string(),
                "https://example.com/token",
                Some(b"client-id"),
                Some(b"client-secret"),
            )
            .await;
            provider.authorization_nonce_required = true;
            provider.authorization_url = Some(endpoint.into());
            provider.client_id_param_name = param.map(str::to_string);
            db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
                .insert_one(&provider)
                .await
                .unwrap();
            let key = insert_pending_user_api_key(&db, &provider.id, None, None).await;
            let before = db
                .collection::<bson::Document>(USER_API_KEYS)
                .find_one(doc! { "_id": &key.id })
                .await
                .unwrap()
                .unwrap();
            let result = super::initiate_oauth_connect(
                &db,
                &enc,
                "https://nyxid.example",
                &key.user_id,
                &provider.id,
                None,
                None,
                &[],
                None,
                key.connection_id.as_deref(),
                None,
                Some(crate::models::oauth_flow_kind::OAuthFlowKind::ChatConnect),
                None,
            )
            .await;
            assert!(matches!(result, Err(AppError::ValidationError(_))));
            assert_eq!(
                db.collection::<OAuthState>(OAUTH_STATES)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0
            );
            assert_eq!(
                db.collection::<bson::Document>(USER_API_KEYS)
                    .find_one(doc! { "_id": &key.id })
                    .await
                    .unwrap()
                    .unwrap(),
                before
            );
        }
    }

    #[tokio::test]
    async fn authorization_nonce_legacy_callback_after_toggle_and_token_contract() {
        crate::test_utils::init_test_audit_chain_hmac_key();
        use wiremock::matchers::{body_string, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let db = connect_test_database("auth_nonce_callback")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        let server = MockServer::start().await;
        for legacy in [true, false] {
            let mut provider = make_test_provider(
                &Uuid::new_v4().to_string(),
                &format!("{}/token", server.uri()),
                Some(b"client-id"),
                Some(b"client-secret"),
            )
            .await;
            provider.authorization_nonce_required = !legacy;
            db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
                .insert_one(&provider)
                .await
                .unwrap();
            let result = super::initiate_oauth_connect(
                &db,
                &enc,
                "https://nyxid.example",
                "actor",
                &provider.id,
                None,
                None,
                &[],
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
            let url = url::Url::parse(&result.authorization_url).unwrap();
            let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
            if legacy {
                db.collection::<bson::Document>(OAUTH_STATES)
                    .update_one(
                        doc! { "_id": &query["state"] },
                        doc! { "$unset": { "authorization_nonce": "" } },
                    )
                    .await
                    .unwrap();
                crate::services::provider_service::update_provider(
                    &db,
                    &enc,
                    &provider.id,
                    crate::services::provider_service::ProviderUpdateInput {
                        authorization_nonce_required: Some(true),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            }
            let saved = db
                .collection::<OAuthState>(OAUTH_STATES)
                .find_one(doc! { "_id": &query["state"] })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(saved.authorization_nonce.is_none(), legacy);
            let verifier = super::super::oauth_state_record_service::decrypt(
                &enc,
                &saved,
                "code_verifier",
                saved.code_verifier.as_deref().unwrap(),
            )
            .await
            .unwrap();
            let expected = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs([
                    ("grant_type", "authorization_code"),
                    ("code", "code"),
                    (
                        "redirect_uri",
                        "https://nyxid.example/api/v1/providers/callback",
                    ),
                    ("client_id", "client-id"),
                    ("client_secret", "client-secret"),
                    ("code_verifier", &verifier),
                ])
                .finish();
            Mock::given(method("POST"))
                .and(path("/token"))
                .and(body_string(expected))
                .respond_with(ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"access_token":"access", "refresh_token":"refresh"}),
                ))
                .expect(1)
                .mount(&server)
                .await;
            super::handle_oauth_callback(
                &db,
                &enc,
                "https://nyxid.example",
                &provider.id,
                "code",
                &query["state"],
            )
            .await
            .unwrap();
            let replay = super::handle_oauth_callback(
                &db,
                &enc,
                "https://nyxid.example",
                &provider.id,
                "code",
                &query["state"],
            )
            .await;
            assert!(replay.is_err());
            server.verify().await;
            server.reset().await;
        }
    }

    async fn make_test_provider(
        id: &str,
        token_url: &str,
        client_id: Option<&[u8]>,
        client_secret: Option<&[u8]>,
    ) -> ProviderConfig {
        let client_id_encrypted = match client_id {
            Some(value) => Some(fixtures::provider(id, "client_id_encrypted", value).await),
            None => None,
        };
        let client_secret_encrypted = match client_secret {
            Some(value) => Some(fixtures::provider(id, "client_secret_encrypted", value).await),
            None => None,
        };
        ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: id.to_string(),
            slug: "test-provider".to_string(),
            name: "Test Provider".to_string(),
            description: None,
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://example.com/authorize".to_string()),
            token_url: Some(token_url.to_string()),
            revocation_url: None,
            revocation: None,
            default_scopes: None,
            client_id_encrypted,
            client_secret_encrypted,
            supports_pkce: true,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: None,
            is_active: true,
            credential_mode: "admin".to_string(),
            token_endpoint_auth_method: "client_secret_post".to_string(),
            token_request_encoding: None,
            oauth_request_headers: Default::default(),
            supports_oauth_scopes: true,
            extra_auth_params: None,
            device_code_format: "rfc8628".to_string(),
            client_id_param_name: None,
            authorization_nonce_required: false,
            oauth_resource: None,
            requires_gateway_url: false,
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    async fn insert_pending_user_api_key(
        db: &mongodb::Database,
        provider_config_id: &str,
        user_oauth_client_id: Option<&str>,
        user_oauth_client_secret: Option<&str>,
    ) -> UserApiKey {
        let connection_id = Uuid::new_v4().to_string();
        let key_id = Uuid::new_v4().to_string();
        let owner = Uuid::new_v4().to_string();
        let refresh_enc = fixtures::key(
            &key_id,
            &owner,
            "refresh_token_encrypted",
            b"stored-refresh-token",
        )
        .await;
        let access_enc =
            fixtures::key(&key_id, &owner, "access_token_encrypted", b"stale-access").await;
        let user_client_id_enc = match user_oauth_client_id {
            Some(cid) => Some(
                fixtures::key(
                    &key_id,
                    &owner,
                    "user_oauth_client_id_encrypted",
                    cid.as_bytes(),
                )
                .await,
            ),
            None => None,
        };
        let user_client_secret_enc = match user_oauth_client_secret {
            Some(s) => Some(
                fixtures::key(
                    &key_id,
                    &owner,
                    "user_oauth_client_secret_encrypted",
                    s.as_bytes(),
                )
                .await,
            ),
            None => None,
        };
        let now = Utc::now();
        let key = UserApiKey {
            secret_context_versions: Default::default(),
            oauth_app_observation: None,
            credential_source: None,
            id: key_id,
            user_id: owner,
            label: "test-key".to_string(),
            credential_type: "oauth2".to_string(),
            credential_encrypted: None,
            access_token_encrypted: Some(access_enc),
            refresh_token_encrypted: Some(refresh_enc),
            token_scopes: Some("openid".to_string()),
            expires_at: Some(now - Duration::minutes(1)),
            provider_config_id: Some(provider_config_id.to_string()),
            connection_id: Some(connection_id),
            oauth_attempt_nonce: None,
            user_oauth_client_id_encrypted: user_client_id_enc,
            user_oauth_client_secret_encrypted: user_client_secret_enc,
            status: "active".to_string(),
            last_used_at: None,
            last_authorized_at: None,
            error_message: None,
            source: Some("user_created".to_string()),
            source_id: None,
            credential_epoch: 1,
            created_at: now,
            updated_at: now,
        };
        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(&key)
            .await
            .unwrap();
        key
    }

    fn refresh_runtime(
        instance: &str,
    ) -> crate::services::coordination_service::ClusterLeaseRuntime {
        crate::services::coordination_service::ClusterLeaseRuntime::new(
            crate::models::coordination::CoordinationHolder {
                instance_id: instance.to_string(),
                generation_id: Uuid::new_v4().to_string(),
            },
            std::time::Duration::from_secs(1),
            std::time::Duration::from_millis(200),
        )
    }

    #[tokio::test]
    async fn user_api_key_refresh_is_single_flight_across_replicas() {
        let Some(db) = connect_test_database("refresh_in_place_single_flight").await else {
            eprintln!("skipping OAuth single-flight test: no local MongoDB available");
            return;
        };
        let encryption_keys = Arc::new(test_encryption_keys());
        let (token_url, _server, requests, request_started, release_response) =
            spawn_counting_token_server(serde_json::json!({
                "access_token": "fresh-access",
                "refresh_token": "rotated-refresh",
                "expires_in": 3600,
            }))
            .await;
        let provider_id = Uuid::new_v4().to_string();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(
                make_test_provider(&provider_id, &token_url, Some(b"client-id"), None).await,
            )
            .await
            .unwrap();
        let key = insert_pending_user_api_key(&db, &provider_id, None, None).await;
        let first_runtime = refresh_runtime("pod-a");
        let contender_observed = Arc::new(Notify::new());
        let second_runtime =
            refresh_runtime("pod-b").with_contender_observer(contender_observed.clone());

        let first_db = db.clone();
        let first_encryption_keys = encryption_keys.clone();
        let first_key = key.clone();
        let first = tokio::spawn(async move {
            super::refresh_user_api_key_with_runtime(
                &first_db,
                &first_encryption_keys,
                &first_key,
                None,
                &first_runtime,
            )
            .await
        });
        request_started.notified().await;

        let second_db = db.clone();
        let second_encryption_keys = encryption_keys.clone();
        let second_key = key.clone();
        let second = tokio::spawn(async move {
            super::refresh_user_api_key_with_runtime(
                &second_db,
                &second_encryption_keys,
                &second_key,
                None,
                &second_runtime,
            )
            .await
        });
        contender_observed.notified().await;
        release_response.notify_one();
        let (first, second) = tokio::join!(first, second);
        let first = first.expect("winner task");
        let second = second.expect("contender task");
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        for refreshed in [first.unwrap(), second.unwrap()] {
            let access =
                crate::services::credential_record_service::CredentialRecord::key(&refreshed)
                    .decrypt(
                        &encryption_keys,
                        "access_token_encrypted",
                        refreshed.access_token_encrypted.as_ref().unwrap(),
                    )
                    .await
                    .unwrap()
                    .to_vec();
            assert_eq!(access, b"fresh-access");
        }
    }

    #[tokio::test]
    async fn stale_refresh_cannot_overwrite_user_credential_replacement() {
        let Some(db) = connect_test_database("refresh_in_place_replacement_fence").await else {
            eprintln!("skipping OAuth replacement-fence test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let (token_url, _server) = spawn_token_server(
            serde_json::json!({
                "access_token": "stale-holder-access",
                "refresh_token": "stale-holder-refresh",
                "expires_in": 3600,
            }),
            axum::http::StatusCode::OK,
        )
        .await;
        let provider_id = Uuid::new_v4().to_string();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(
                make_test_provider(&provider_id, &token_url, Some(b"client-id"), None).await,
            )
            .await
            .unwrap();
        let stale = insert_pending_user_api_key(&db, &provider_id, None, None).await;
        let replacement_access = fixtures::key(
            &stale.id,
            &stale.user_id,
            "access_token_encrypted",
            b"replacement-access",
        )
        .await;
        let replacement_refresh = fixtures::key(
            &stale.id,
            &stale.user_id,
            "refresh_token_encrypted",
            b"replacement-refresh",
        )
        .await;
        db.collection::<UserApiKey>(USER_API_KEYS)
            .update_one(
                doc! { "_id": &stale.id },
                vec![doc! { "$set": {
                    "access_token_encrypted": bson::Binary {
                        subtype: bson::spec::BinarySubtype::Generic,
                        bytes: replacement_access,
                    },
                    "refresh_token_encrypted": bson::Binary {
                        subtype: bson::spec::BinarySubtype::Generic,
                        bytes: replacement_refresh,
                    },
                    "credential_epoch": {
                        "$add": [{ "$ifNull": ["$credential_epoch", 1_i64] }, 1_i64]
                    },
                    "updated_at": bson::DateTime::from_chrono(Utc::now() + Duration::seconds(1)),
                }}],
            )
            .await
            .unwrap();

        let error = super::refresh_user_api_key_under_lease(&db, &encryption_keys, &stale, None)
            .await
            .expect_err("a source already replaced before entry must fail before dispatch");
        assert!(
            matches!(error,AppError::Conflict(ref message) if message=="Credential changed before refresh")
        );
        let returned = db
            .collection::<UserApiKey>(USER_API_KEYS)
            .find_one(doc! {"_id":&stale.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(returned.credential_epoch, 2);
        let stored_access =
            crate::services::credential_record_service::CredentialRecord::key(&returned)
                .decrypt(
                    &encryption_keys,
                    "access_token_encrypted",
                    returned.access_token_encrypted.as_ref().unwrap(),
                )
                .await
                .unwrap()
                .to_vec();
        assert_eq!(stored_access, b"replacement-access");
    }

    #[tokio::test]
    async fn held_upstream_refresh_cannot_overwrite_production_credential_replacement() {
        crate::test_utils::init_test_audit_chain_hmac_key();
        let db = connect_test_database("held_refresh_production_replacement")
            .await
            .unwrap();
        let keys = test_encryption_keys();
        let (token_url,server,requests,entered,release)=spawn_counting_token_server(
            serde_json::json!({"access_token":"late-refresh-access","refresh_token":"late-refresh-token","expires_in":3600})
        ).await;
        let revocations = Arc::new(AtomicUsize::new(0));
        let counted = revocations.clone();
        let app = axum::Router::new().route(
            "/revoke",
            axum::routing::post(move || {
                let counted = counted.clone();
                async move {
                    counted.fetch_add(1, Ordering::SeqCst);
                    axum::http::StatusCode::OK
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let revocation_url = format!("http://{}/revoke", listener.local_addr().unwrap());
        let revocation_server =
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let provider_id = Uuid::new_v4().to_string();
        let mut provider =
            make_test_provider(&provider_id, &token_url, Some(b"client-id"), None).await;
        provider.revocation = Some(
            serde_json::from_value(serde_json::json!({
                "style":"rfc7009", "url":&revocation_url, "auth":"none",
                "request_encoding":"form", "revokes_grant":false, "effect_scope":"token_only"
            }))
            .unwrap(),
        );
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(provider)
            .await
            .unwrap();
        let stale = insert_pending_user_api_key(&db, &provider_id, None, None).await;
        let refresh = super::refresh_user_api_key_under_lease(&db, &keys, &stale, None);
        let replace = async {
            entered.notified().await;
            // Providers may return an already existing token. Import the exact
            // held response under a retained org before the response arrives.
            // PD-1 preserves its local row while the late personal issuance
            // retains its independent upstream revocation obligation.
            let org = Uuid::new_v4().to_string();
            db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
                .insert_one(crate::test_utils::test_user(
                    &org,
                    crate::models::user::UserType::Org,
                ))
                .await
                .unwrap();
            let retained = crate::services::user_api_key_service::create_api_key(
                &db,
                &keys,
                &org,
                crate::services::user_api_key_service::CreateApiKeyParams {
                    label: "Retained provider copy",
                    credential_type: "oauth2",
                    credential: "",
                    access_token: Some("late-refresh-access"),
                    refresh_token: Some("late-refresh-token"),
                    token_scopes: None,
                    expires_at: None,
                    provider_config_id: Some(&provider_id),
                    connection_id: None,
                    oauth_client_id: None,
                    oauth_client_secret: None,
                    status: "active",
                    source: None,
                    source_id: None,
                },
            )
            .await
            .unwrap();
            crate::services::user_api_key_service::update_api_key(
                &db,
                &keys,
                &stale.user_id,
                &stale.id,
                None,
                Some("replacement-access"),
            )
            .await
            .unwrap();
            let winner = db
                .collection::<bson::Document>(USER_API_KEYS)
                .find_one(doc! {"_id":&stale.id})
                .await
                .unwrap()
                .unwrap();
            release.notify_one();
            (winner, retained)
        };
        let (result, (winner, retained)) =
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                tokio::join!(refresh, replace)
            })
            .await
            .expect("held refresh race must complete");
        let result = result.unwrap();
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert_eq!(result.credential_epoch, 2);
        let live = db
            .collection::<bson::Document>(USER_API_KEYS)
            .find_one(doc! {"_id":&stale.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            live, winner,
            "late refresh must preserve the replacement's exact storage and authority"
        );
        let plaintext = crate::services::credential_record_service::CredentialRecord::key(&result)
            .text(
                &keys,
                "access_token_encrypted",
                result.access_token_encrypted.as_deref().unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(plaintext.as_str(), "replacement-access");
        assert!(result.refresh_token_encrypted.is_none());
        // The response remains independently discoverable for safe disposition;
        // losing the material CAS cannot silently discard an upstream issuance.
        let effect = db
            .collection::<bson::Document>("personal_erasure_effects")
            .find_one(doc! {"user_id":&stale.user_id,"kind":"oauth_issuance"})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(effect.get_str("status").unwrap(), "received");
        assert_eq!(
            effect.get_str("reason").unwrap(),
            "provider_install_pending"
        );
        assert!(effect.contains_key("capability_encrypted"));
        let effect_id = effect.get_str("_id").unwrap();
        db.collection::<bson::Document>("personal_erasure_effects")
            .update_one(doc! {"_id":effect_id}, vec![doc! {"$set":{"updated_at":{"$dateSubtract":{"startDate":"$$NOW","unit":"second","amount":121}}}}])
            .await.unwrap();
        let state = crate::test_utils::test_app_state(db.clone());
        crate::services::personal_erasure_service::process_one(&state)
            .await
            .unwrap();
        crate::services::personal_erasure_service::provider::reconcile_effect(
            &db,
            &keys,
            "operator",
            &stale.user_id,
            &crate::services::personal_erasure_service::provider::EffectReconciliationRequest {
                effect_id: effect_id.into(),
                action: "retry".into(),
                evidence_reference: "held-copy review".into(),
                expected_retry_generation: 0,
                idempotency_key: Uuid::new_v4().to_string(),
            },
        )
        .await
        .unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            crate::services::personal_erasure_service::process_one(&state),
        )
        .await
        .expect("explicit retry must deliver the preserved late issuance")
        .unwrap();
        assert_eq!(
            requests.load(Ordering::SeqCst),
            1,
            "revocation must not repeat the OAuth refresh"
        );
        assert_eq!(
            revocations.load(Ordering::SeqCst),
            2,
            "the preserved access and refresh tokens must each reach the provider despite another owner's copy"
        );
        let blocked = db
            .collection::<bson::Document>("personal_erasure_effects")
            .find_one(doc! {"_id":effect_id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(blocked.get_str("status").unwrap(), "complete");
        assert_eq!(
            blocked.get_str("reason").unwrap(),
            "provider_revocation_confirmed"
        );
        assert!(!blocked.contains_key("capability_encrypted"));
        let org_live = db
            .collection::<UserApiKey>(USER_API_KEYS)
            .find_one(doc! {"_id":&retained.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(org_live.status, "active");
        let retained_access =
            crate::services::credential_record_service::CredentialRecord::key(&org_live)
                .text(
                    &keys,
                    "access_token_encrypted",
                    org_live.access_token_encrypted.as_deref().unwrap(),
                )
                .await
                .unwrap();
        assert_eq!(retained_access.as_str(), "late-refresh-access");
        revocation_server.abort();
        server.abort();
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn stale_refresh_failure_cannot_fail_user_credential_replacement() {
        let Some(db) = connect_test_database("refresh_failure_replacement_fence").await else {
            eprintln!("skipping OAuth failure-fence test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let (token_url, _server) = spawn_token_server(
            serde_json::json!({ "error": "invalid_grant" }),
            axum::http::StatusCode::UNAUTHORIZED,
        )
        .await;
        let provider_id = Uuid::new_v4().to_string();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(
                make_test_provider(&provider_id, &token_url, Some(b"client-id"), None).await,
            )
            .await
            .unwrap();
        let stale = insert_pending_user_api_key(&db, &provider_id, None, None).await;
        db.collection::<UserApiKey>(USER_API_KEYS)
            .update_one(
                doc! { "_id": &stale.id },
                vec![doc! { "$set": {
                    "credential_epoch": {
                        "$add": [{ "$ifNull": ["$credential_epoch", 1_i64] }, 1_i64]
                    },
                    "updated_at": bson::DateTime::from_chrono(Utc::now() + Duration::seconds(1)),
                }}],
            )
            .await
            .unwrap();

        super::refresh_user_api_key_under_lease(&db, &encryption_keys, &stale, None)
            .await
            .expect_err("provider rejection remains an error");
        let stored = db
            .collection::<UserApiKey>(USER_API_KEYS)
            .find_one(doc! { "_id": &stale.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.credential_epoch, 2);
        assert_eq!(stored.status, "active");
    }

    // ───────────────────────────────────────────────────────────────────
    // initiate_oauth_connect: BYO provenance embed (B3) + platform scope
    // allowlist (B4) — the one-click connector invariants
    // ───────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn initiate_embeds_legacy_byo_creds_onto_connection_key() {
        let Some(db) = connect_test_database("initiate_embed_byo").await else {
            eprintln!("skipping initiate embed test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();

        // Provider in "both" mode WITH platform creds, but the user also has a
        // legacy provider-level BYO credential row -> resolve_oauth_credentials
        // must prefer the BYO client, and initiation must pin it onto the key.
        let provider_id = Uuid::new_v4().to_string();
        let mut provider = make_test_provider(
            &provider_id,
            "https://example.com/token",
            Some(b"platform-client-id"),
            Some(b"platform-secret"),
        )
        .await;
        provider.credential_mode = "both".to_string();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        // The connection placeholder carries NO embedded creds yet.
        let key = insert_pending_user_api_key(&db, &provider_id, None, None).await;
        let user_id = key.user_id.clone();
        let connection_id = key.connection_id.clone().unwrap();

        // Legacy user-level BYO credential for (user, provider).
        let creds_id = Uuid::new_v4().to_string();
        let byo_cid = fixtures::user_client(
            &creds_id,
            &user_id,
            "client_id_encrypted",
            b"user-byo-client-id",
        )
        .await;
        let byo_sec = fixtures::user_client(
            &creds_id,
            &user_id,
            "client_secret_encrypted",
            b"user-byo-secret",
        )
        .await;
        db.collection::<crate::models::user_provider_credentials::UserProviderCredentials>(
            crate::models::user_provider_credentials::COLLECTION_NAME,
        )
        .insert_one(
            &crate::models::user_provider_credentials::UserProviderCredentials {
                secret_context_versions: Default::default(),
                id: creds_id,
                user_id: user_id.clone(),
                provider_config_id: provider_id.clone(),
                client_id_encrypted: Some(byo_cid),
                client_secret_encrypted: Some(byo_sec),
                label: None,
                state_version: 1,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            },
        )
        .await
        .unwrap();

        let auth_url = super::initiate_oauth_connect(
            &db,
            &encryption_keys,
            "http://localhost:3001",
            &user_id,
            &provider_id,
            None,
            Some("/keys"),
            &[],
            None,
            Some(&connection_id),
            None,
            None,
            None,
        )
        .await
        .expect("initiation should succeed");

        // The redirect carries the BYO client id, not the platform one.
        assert!(
            auth_url.authorization_url.contains("user-byo-client-id"),
            "authorize URL must use the resolved BYO client"
        );

        // And the BYO creds are now embedded on the connection key, so refresh
        // and reconnect stay on the client that issues this grant.
        let updated = db
            .collection::<UserApiKey>(USER_API_KEYS)
            .find_one(doc! { "_id": &key.id })
            .await
            .unwrap()
            .unwrap();
        let embedded_cid =
            crate::services::credential_record_service::CredentialRecord::key(&updated)
                .decrypt(
                    &encryption_keys,
                    "user_oauth_client_id_encrypted",
                    updated
                        .user_oauth_client_id_encrypted
                        .as_ref()
                        .expect("embedded"),
                )
                .await
                .unwrap();
        assert_eq!(
            std::str::from_utf8(&embedded_cid).unwrap(),
            "user-byo-client-id"
        );
    }

    #[tokio::test]
    async fn initiate_managed_forces_platform_despite_legacy_byo() {
        // P0: a connection pinned to credential_source="platform" (the "NyxID
        // managed" choice) must use the provider's platform client even when
        // the user ALSO has a legacy provider-level BYO credential row — which
        // "both"-mode precedence would otherwise prefer.
        let Some(db) = connect_test_database("initiate_managed_forces_platform").await else {
            eprintln!("skipping managed-forces-platform test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();

        let provider_id = Uuid::new_v4().to_string();
        let mut provider = make_test_provider(
            &provider_id,
            "https://example.com/token",
            Some(b"platform-client-id"),
            Some(b"platform-secret"),
        )
        .await;
        provider.credential_mode = "both".to_string();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        // Managed connection: no embedded BYO, pinned source = "platform".
        let key = insert_pending_user_api_key(&db, &provider_id, None, None).await;
        db.collection::<UserApiKey>(USER_API_KEYS)
            .update_one(
                doc! { "_id": &key.id },
                doc! { "$set": { "credential_source": "platform" } },
            )
            .await
            .unwrap();
        let connection_id = key.connection_id.clone().unwrap();

        // The user ALSO has a legacy provider-level BYO row — "both" precedence
        // would pick this if the pin were not honored.
        let creds_id = Uuid::new_v4().to_string();
        let byo_cid = fixtures::user_client(
            &creds_id,
            &key.user_id,
            "client_id_encrypted",
            b"legacy-byo-client-id",
        )
        .await;
        let byo_sec = fixtures::user_client(
            &creds_id,
            &key.user_id,
            "client_secret_encrypted",
            b"legacy-byo-secret",
        )
        .await;
        db.collection::<crate::models::user_provider_credentials::UserProviderCredentials>(
            crate::models::user_provider_credentials::COLLECTION_NAME,
        )
        .insert_one(
            &crate::models::user_provider_credentials::UserProviderCredentials {
                secret_context_versions: Default::default(),
                id: creds_id,
                user_id: key.user_id.clone(),
                provider_config_id: provider_id.clone(),
                client_id_encrypted: Some(byo_cid),
                client_secret_encrypted: Some(byo_sec),
                label: None,
                state_version: 1,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            },
        )
        .await
        .unwrap();

        let auth_url = super::initiate_oauth_connect(
            &db,
            &encryption_keys,
            "http://localhost:3001",
            &key.user_id,
            &provider_id,
            None,
            Some("/keys"),
            &[],
            None,
            Some(&connection_id),
            None,
            None,
            None,
        )
        .await
        .expect("initiation should succeed");

        assert!(
            auth_url.authorization_url.contains("platform-client-id"),
            "managed pin must use the platform client, got: {}",
            auth_url.authorization_url
        );
        assert!(
            !auth_url.authorization_url.contains("legacy-byo-client-id"),
            "managed pin must NOT fall through to the user's legacy BYO client"
        );

        // The platform connection is never re-embedded with creds (stays
        // centrally rotatable).
        let after = db
            .collection::<UserApiKey>(USER_API_KEYS)
            .find_one(doc! { "_id": &key.id })
            .await
            .unwrap()
            .unwrap();
        assert!(
            after.user_oauth_client_id_encrypted.is_none(),
            "platform connection must not embed client credentials"
        );
    }

    #[tokio::test]
    async fn initiate_byo_reconnect_stays_on_own_client_after_platform_provisioned() {
        // Reconnect provenance (Qwen MISSING #1): a connection created BYO must
        // keep using the user's own client on reconnect, even after ops later
        // provisions a platform app on the same provider. Reconnect threads the
        // existing key's connection_id; the embedded BYO creds + credential_source
        // must win over "both"-mode / platform.
        let Some(db) = connect_test_database("initiate_byo_reconnect_stays").await else {
            eprintln!("skipping byo-reconnect test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();

        // Provider now has a platform app (ops provisioned it after the user
        // connected with their own).
        let provider_id = Uuid::new_v4().to_string();
        let mut provider = make_test_provider(
            &provider_id,
            "https://example.com/token",
            Some(b"platform-client-id"),
            Some(b"platform-secret"),
        )
        .await;
        provider.credential_mode = "both".to_string();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        // Existing BYO connection: embedded own-app creds + source pinned "byo".
        let key = insert_pending_user_api_key(
            &db,
            &provider_id,
            Some("my-own-client-id"),
            Some("my-own-secret"),
        )
        .await;
        db.collection::<UserApiKey>(USER_API_KEYS)
            .update_one(
                doc! { "_id": &key.id },
                doc! { "$set": { "credential_source": "byo" } },
            )
            .await
            .unwrap();
        let connection_id = key.connection_id.clone().unwrap();

        // Reconnect = initiate again threading the same connection_id.
        let auth_url = super::initiate_oauth_connect(
            &db,
            &encryption_keys,
            "http://localhost:3001",
            &key.user_id,
            &provider_id,
            None,
            Some("/keys"),
            &[],
            None,
            Some(&connection_id),
            None,
            None,
            None,
        )
        .await
        .expect("reconnect should succeed");

        assert!(
            auth_url.authorization_url.contains("my-own-client-id"),
            "BYO reconnect must keep the user's own client, got: {}",
            auth_url.authorization_url
        );
        assert!(
            !auth_url.authorization_url.contains("platform-client-id"),
            "BYO reconnect must NOT flip to the platform client"
        );
    }

    #[tokio::test]
    async fn google_product_oauth_resolves_connection_scopes_and_owner() {
        use crate::models::downstream_service::{COLLECTION_NAME as SERVICES, DownstreamService};
        use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
        use crate::services::google_workspace::{
            CALENDAR, DRIVE, GMAIL_READONLY, GMAIL_SEND, GoogleProduct,
        };

        let db = connect_test_database("google_product_oauth")
            .await
            .expect("local MongoDB");
        let enc = test_encryption_keys();
        let mut provider = make_test_provider(
            &Uuid::new_v4().to_string(),
            "https://oauth2.googleapis.com/token",
            Some(b"shared-client"),
            Some(b"shared-secret"),
        )
        .await;
        provider.slug = "google".into();
        provider.default_scopes = Some(vec!["openid".into(), "email".into(), "profile".into()]);
        provider.extra_auth_params = Some(HashMap::from([
            ("access_type".into(), "offline".into()),
            ("prompt".into(), "consent".into()),
        ]));
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        for slug in [
            "api-google-workspace",
            "api-google-calendar",
            "api-google-drive",
            "api-google-gmail",
            "api-google-docs",
            "api-google-sheets",
            "api-google-slides",
        ] {
            let product = GoogleProduct::from_slug(slug).unwrap();
            let key = insert_pending_user_api_key(&db, &provider.id, None, None).await;
            let conn = key.connection_id.as_deref();
            let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
            catalog.id = Uuid::new_v4().to_string();
            catalog.slug = slug.into();
            catalog.provider_config_id = Some(provider.id.clone());
            db.collection::<DownstreamService>(SERVICES)
                .insert_one(&catalog)
                .await
                .unwrap();
            // The user may rename their service; resolve the product from its catalog link.
            let mut service = crate::test_utils::test_user_service(
                &Uuid::new_v4().to_string(),
                &key.user_id,
                "renamed-google",
                "endpoint",
                Some(&catalog.id),
                None,
            );
            service.api_key_id = Some(key.id.clone());
            db.collection::<UserService>(USER_SERVICES)
                .insert_one(&service)
                .await
                .unwrap();
            for org_flow in [false, true] {
                let (actor, owner) = if org_flow {
                    ("org-admin", Some(key.user_id.as_str()))
                } else {
                    (key.user_id.as_str(), None)
                };
                let result = super::initiate_oauth_connect(
                    &db,
                    &enc,
                    "http://localhost:3001",
                    actor,
                    &provider.id,
                    owner,
                    None,
                    &[],
                    None,
                    conn,
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();
                let url = url::Url::parse(&result.authorization_url).unwrap();
                let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
                assert_eq!(query["scope"], product.default_scopes().join(" "));
                assert_eq!(query["client_id"], "shared-client");
                assert_eq!(
                    query["redirect_uri"],
                    "http://localhost:3001/api/v1/providers/callback"
                );
                assert_eq!(query["access_type"], "offline");
                assert_eq!(query["code_challenge_method"], "S256");
            }
            if matches!(product, GoogleProduct::Workspace | GoogleProduct::Gmail) {
                for use_override in [false, true] {
                    let extra = vec![GMAIL_SEND.to_string()];
                    let selected = vec![
                        "openid".to_string(),
                        GMAIL_READONLY.to_string(),
                        GMAIL_SEND.to_string(),
                    ];
                    let (additional, scope_override) = if use_override {
                        (&[][..], Some(selected.as_slice()))
                    } else {
                        (extra.as_slice(), None)
                    };
                    let result = super::initiate_oauth_connect(
                        &db,
                        &enc,
                        "http://localhost:3001",
                        &key.user_id,
                        &provider.id,
                        None,
                        None,
                        additional,
                        scope_override,
                        conn,
                        None,
                        None,
                        None,
                    )
                    .await
                    .unwrap();
                    let url = url::Url::parse(&result.authorization_url).unwrap();
                    let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
                    let scopes: Vec<_> = query["scope"].split_whitespace().collect();
                    assert!(scopes.contains(&GMAIL_READONLY));
                    assert!(scopes.contains(&GMAIL_SEND));
                    if use_override {
                        assert_eq!(scopes, vec!["openid", GMAIL_READONLY, GMAIL_SEND]);
                    }
                }
            }
            if matches!(product, GoogleProduct::Workspace | GoogleProduct::Gmail) {
                for scopes in [vec![], vec![GMAIL_READONLY.to_string()]] {
                    let result = super::initiate_oauth_connect(
                        &db,
                        &enc,
                        "http://localhost:3001",
                        &key.user_id,
                        &provider.id,
                        None,
                        None,
                        &[],
                        Some(&scopes),
                        conn,
                        None,
                        None,
                        None,
                    )
                    .await
                    .unwrap();
                    let url = url::Url::parse(&result.authorization_url).unwrap();
                    let requested = url
                        .query_pairs()
                        .find(|(name, _)| name == "scope")
                        .map(|(_, value)| value.into_owned());
                    assert_eq!(requested, (!scopes.is_empty()).then(|| scopes.join(" ")));
                }
            }
            let forbidden = match product {
                GoogleProduct::Calendar => DRIVE,
                GoogleProduct::Drive
                | GoogleProduct::Docs
                | GoogleProduct::Sheets
                | GoogleProduct::Slides => CALENDAR,
                GoogleProduct::Workspace | GoogleProduct::Gmail => {
                    "https://www.googleapis.com/auth/gmail.modify"
                }
            };
            for use_override in [false, true] {
                let scopes = vec![forbidden.to_string()];
                let (additional, scope_override) = if use_override {
                    (&[][..], Some(scopes.as_slice()))
                } else {
                    (scopes.as_slice(), None)
                };
                let err = super::initiate_oauth_connect(
                    &db,
                    &enc,
                    "http://localhost:3001",
                    &key.user_id,
                    &provider.id,
                    None,
                    None,
                    additional,
                    scope_override,
                    conn,
                    None,
                    None,
                    None,
                )
                .await
                .unwrap_err();
                assert!(matches!(err, AppError::ValidationError(_)));
            }
            let err = super::google_product_for_connection(&db, "different-owner", &provider, conn)
                .await
                .unwrap_err();
            assert!(matches!(err, AppError::NotFound(_)));
        }
    }

    #[tokio::test]
    async fn google_mail_callback_accepts_partial_grants() {
        crate::test_utils::init_test_audit_chain_hmac_key();
        use crate::models::downstream_service::{COLLECTION_NAME as SERVICES, DownstreamService};
        use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
        use crate::services::google_workspace::{GMAIL_READONLY, GMAIL_SEND};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let db = connect_test_database("google_mail_required_grant")
            .await
            .expect("local MongoDB");
        let enc = test_encryption_keys();
        let server = MockServer::start().await;
        let mut provider = make_test_provider(
            &Uuid::new_v4().to_string(),
            &format!("{}/token", server.uri()),
            Some(b"shared-client"),
            Some(b"shared-secret"),
        )
        .await;
        provider.slug = "google".into();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        for slug in ["api-google-workspace", "api-google-gmail"] {
            let key = insert_pending_user_api_key(&db, &provider.id, None, None).await;
            let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
            catalog.id = Uuid::new_v4().to_string();
            catalog.slug = slug.into();
            catalog.provider_config_id = Some(provider.id.clone());
            db.collection::<DownstreamService>(SERVICES)
                .insert_one(&catalog)
                .await
                .unwrap();
            let mut service = crate::test_utils::test_user_service(
                &Uuid::new_v4().to_string(),
                &key.user_id,
                "renamed-google",
                "endpoint",
                Some(&catalog.id),
                None,
            );
            service.api_key_id = Some(key.id.clone());
            db.collection::<UserService>(USER_SERVICES)
                .insert_one(&service)
                .await
                .unwrap();
            let granted = format!("openid {GMAIL_READONLY} {GMAIL_SEND}");
            for scope in [
                None,
                Some("openid email"),
                Some(GMAIL_READONLY),
                Some(granted.as_str()),
            ] {
                server.reset().await;
                let mut response = serde_json::json!({"access_token": "google-access", "refresh_token": "google-refresh", "expires_in": 3600});
                if let Some(scope) = scope {
                    response["scope"] = scope.into();
                }
                Mock::given(method("POST"))
                    .and(path("/token"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(response))
                    .mount(&server)
                    .await;
                let started = super::initiate_oauth_connect(
                    &db,
                    &enc,
                    "http://localhost:3001",
                    &key.user_id,
                    &provider.id,
                    None,
                    None,
                    &[],
                    None,
                    key.connection_id.as_deref(),
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();
                let url = url::Url::parse(&started.authorization_url).unwrap();
                let state = url
                    .query_pairs()
                    .find(|(name, _)| name == "state")
                    .unwrap()
                    .1
                    .into_owned();
                let result = super::handle_oauth_callback(
                    &db,
                    &enc,
                    "http://localhost:3001",
                    &provider.id,
                    "test-code",
                    &state,
                )
                .await;
                let saved = db
                    .collection::<UserApiKey>(USER_API_KEYS)
                    .find_one(doc! {"_id": &key.id})
                    .await
                    .unwrap()
                    .unwrap();
                result.unwrap();
                assert_eq!(saved.status, "active");
                assert!(saved.access_token_encrypted.is_some());
                assert_eq!(
                    saved.token_scopes.as_deref(),
                    scope.or(key.token_scopes.as_deref())
                );
            }
        }
    }

    #[tokio::test]
    async fn google_managed_connections_refresh_with_rotated_shared_secret() {
        crate::test_utils::init_test_audit_chain_hmac_key();
        let db = connect_test_database("google_shared_secret_rotation")
            .await
            .expect("local MongoDB");
        let enc = test_encryption_keys();
        let requests = Arc::new(std::sync::Mutex::new(Vec::<HashMap<String, String>>::new()));
        let captured = requests.clone();
        let app = axum::Router::new().route(
            "/token",
            axum::routing::post(
                move |axum::Form(form): axum::Form<HashMap<String, String>>| {
                    captured.lock().unwrap().push(form);
                    async {
                        axum::Json(serde_json::json!({
                            "access_token": "refreshed-google-access", "expires_in": 3600,
                        }))
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let token_url = format!("http://{}/token", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let mut provider = make_test_provider(
            &Uuid::new_v4().to_string(),
            &token_url,
            Some(b"shared-google-client"),
            Some(b"old-secret"),
        )
        .await;
        provider.slug = "google".into();
        let providers = db.collection::<ProviderConfig>(PROVIDER_CONFIGS);
        providers.insert_one(&provider).await.unwrap();
        let mut keys = Vec::new();
        for _ in 0..2 {
            keys.push(insert_pending_user_api_key(&db, &provider.id, None, None).await);
        }
        providers
            .update_one(
                doc! { "_id": &provider.id },
                doc! { "$set": {
                    "client_secret_encrypted": bson::Binary {
                        subtype: bson::spec::BinarySubtype::Generic,
                        bytes: fixtures::provider(&provider.id, "client_secret_encrypted", b"rotated-secret").await,
                    },
                }},
            )
            .await
            .unwrap();
        for key in &keys {
            let refreshed = super::refresh_user_api_key_in_place(&db, &enc, key, None)
                .await
                .unwrap();
            assert_eq!(refreshed.status, "active");
            assert_eq!(
                crate::services::credential_record_service::CredentialRecord::key(&refreshed)
                    .decrypt(
                        &enc,
                        "access_token_encrypted",
                        refreshed.access_token_encrypted.as_ref().unwrap()
                    )
                    .await
                    .unwrap()
                    .to_vec(),
                b"refreshed-google-access"
            );
            assert_eq!(refreshed.credential_epoch, key.credential_epoch);
        }
        server.abort();
        let captured = requests.lock().unwrap();
        assert_eq!(captured.len(), 2);
        for form in captured.iter() {
            assert_eq!(form["client_id"], "shared-google-client");
            assert_eq!(form["client_secret"], "rotated-secret");
            assert_eq!(form["grant_type"], "refresh_token");
        }
    }

    #[tokio::test]
    async fn initiate_rejects_non_allowlisted_scope_on_platform_app() {
        let Some(db) = connect_test_database("initiate_scope_gate").await else {
            eprintln!("skipping scope-gate test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();

        // GitHub-slug provider, platform creds present, no BYO -> the platform
        // scope allowlist applies. `delete_repo` is off the list.
        let provider_id = Uuid::new_v4().to_string();
        let mut provider = make_test_provider(
            &provider_id,
            "https://github.com/login/oauth/access_token",
            Some(b"gh-client-id"),
            Some(b"gh-secret"),
        )
        .await;
        provider.slug = "github".to_string();
        provider.default_scopes = Some(vec!["read:user".into(), "user:email".into()]);
        provider.credential_mode = "both".to_string();
        provider.authorization_url = Some("https://github.com/login/oauth/authorize".to_string());
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        let key = insert_pending_user_api_key(&db, &provider_id, None, None).await;
        let connection_id = key.connection_id.clone().unwrap();

        // A non-allowlisted scope is rejected before any redirect is built.
        for rejected in ["delete_repo", "write:org", "some:future:scope"] {
            let err = super::initiate_oauth_connect(
                &db,
                &encryption_keys,
                "http://localhost:3001",
                &key.user_id,
                &provider_id,
                None,
                None,
                &[],
                Some(&["read:user".to_string(), rejected.to_string()]),
                Some(&connection_id),
                None,
                None,
                None,
            )
            .await
            .expect_err("unreviewed or excluded scopes must be rejected on the shared app");
            assert!(matches!(err, AppError::ValidationError(_)), "got {err:?}");
        }

        // Both connect-link additions and wizard exact overrides use this
        // same shared-app gate. No provider requests are made by initiation.
        for scope in ["read:project", "project"] {
            for use_override in [false, true] {
                let additions = vec![scope.to_string()];
                let selection = vec![
                    "read:user".to_string(),
                    "repo".to_string(),
                    scope.to_string(),
                ];
                let (additional, scope_override) = if use_override {
                    (&[][..], Some(selection.as_slice()))
                } else {
                    (additions.as_slice(), None)
                };
                let started = super::initiate_oauth_connect(
                    &db,
                    &encryption_keys,
                    "http://localhost:3001",
                    &key.user_id,
                    &provider_id,
                    None,
                    None,
                    additional,
                    scope_override,
                    Some(&connection_id),
                    None,
                    None,
                    None,
                )
                .await
                .expect("Projects must be offered on the shared app");
                let url = url::Url::parse(&started.authorization_url).unwrap();
                let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
                assert_eq!(params["client_id"], "gh-client-id");
                assert!(
                    params["scope"]
                        .split_whitespace()
                        .any(|value| value == scope)
                );
                if use_override {
                    assert_eq!(params["scope"], selection.join(" "));
                }
            }
        }
    }

    #[tokio::test]
    async fn refresh_user_api_key_in_place_provider_owned_creds() {
        let Some(db) = connect_test_database("refresh_in_place_provider_creds").await else {
            eprintln!("skipping refresh_user_api_key_in_place test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let (token_url, _server) = spawn_token_server(
            serde_json::json!({
                "access_token": "fresh-access-token",
                "refresh_token": "fresh-refresh-token",
                "expires_in": 3600,
                "scope": "openid profile",
            }),
            axum::http::StatusCode::OK,
        )
        .await;

        // Provider-owned creds (codex/OpenAI scenario): provider has
        // client_id_encrypted, the UserApiKey does NOT carry BYO creds.
        let provider_id = Uuid::new_v4().to_string();
        let provider =
            make_test_provider(&provider_id, &token_url, Some(b"admin-client-id"), None).await;
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        let key = insert_pending_user_api_key(&db, &provider_id, None, None).await;

        let refreshed = super::refresh_user_api_key_in_place(&db, &encryption_keys, &key, None)
            .await
            .expect("refresh should succeed");

        assert_eq!(refreshed.status, "active");
        assert!(refreshed.error_message.is_none());
        // Access token updated to the mock's value (decrypt to verify).
        let bytes = crate::services::credential_record_service::CredentialRecord::key(&refreshed)
            .decrypt(
                &encryption_keys,
                "access_token_encrypted",
                refreshed.access_token_encrypted.as_ref().unwrap(),
            )
            .await
            .unwrap()
            .to_vec();
        assert_eq!(String::from_utf8(bytes).unwrap(), "fresh-access-token");
        assert_eq!(refreshed.token_scopes.as_deref(), Some("openid profile"));
        assert_eq!(
            refreshed.oauth_app_observation.as_ref().unwrap().source,
            "platform"
        );
        assert_eq!(
            refreshed
                .oauth_app_observation
                .as_ref()
                .unwrap()
                .credential_epoch,
            key.credential_epoch
        );
        assert_eq!(refreshed.credential_source, key.credential_source);
        // expires_at advanced past now.
        assert!(refreshed.expires_at.unwrap() > Utc::now());
    }

    #[tokio::test]
    async fn refresh_user_api_key_in_place_byo_creds_lark() {
        let Some(db) = connect_test_database("refresh_in_place_byo_creds").await else {
            eprintln!("skipping refresh_user_api_key_in_place test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let (token_url, _server) = spawn_token_server(
            serde_json::json!({
                "access_token": "byo-access-token",
                "refresh_token": "byo-refresh-token",
                "expires_in": 7200,
            }),
            axum::http::StatusCode::OK,
        )
        .await;

        // Lark scenario: provider has NO admin client_id; the UserApiKey
        // carries the user-provided OAuth client_id/secret.
        let provider_id = Uuid::new_v4().to_string();
        let provider = make_test_provider(&provider_id, &token_url, None, None).await;
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        let key = insert_pending_user_api_key(
            &db,
            &provider_id,
            Some("byo-client-id"),
            Some("byo-client-secret"),
        )
        .await;

        let refreshed = super::refresh_user_api_key_in_place(&db, &encryption_keys, &key, None)
            .await
            .expect("BYO refresh should succeed");

        assert_eq!(refreshed.status, "active");
        let bytes = crate::services::credential_record_service::CredentialRecord::key(&refreshed)
            .decrypt(
                &encryption_keys,
                "access_token_encrypted",
                refreshed.access_token_encrypted.as_ref().unwrap(),
            )
            .await
            .unwrap()
            .to_vec();
        assert_eq!(String::from_utf8(bytes).unwrap(), "byo-access-token");
        assert_eq!(
            refreshed.oauth_app_observation.as_ref().unwrap().source,
            "byo"
        );
        assert_eq!(
            refreshed
                .oauth_app_observation
                .as_ref()
                .unwrap()
                .credential_epoch,
            key.credential_epoch
        );
        assert_eq!(refreshed.credential_source, key.credential_source);
    }

    #[tokio::test]
    async fn refresh_user_api_key_in_place_writes_failed_on_4xx() {
        let Some(db) = connect_test_database("refresh_in_place_failure").await else {
            eprintln!("skipping refresh_user_api_key_in_place test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let (token_url, _server) = spawn_token_server(
            serde_json::json!({"error": "invalid_grant"}),
            axum::http::StatusCode::UNAUTHORIZED,
        )
        .await;

        let provider_id = Uuid::new_v4().to_string();
        let provider =
            make_test_provider(&provider_id, &token_url, Some(b"admin-client-id"), None).await;
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        let key = insert_pending_user_api_key(&db, &provider_id, None, None).await;

        let err = super::refresh_user_api_key_in_place(&db, &encryption_keys, &key, None)
            .await
            .expect_err("expected Err on 4xx refresh");
        assert!(matches!(err, AppError::Internal(_)));

        // Status persisted as "failed" (not "refresh_failed" — see doc §4.7).
        let updated = db
            .collection::<UserApiKey>(USER_API_KEYS)
            .find_one(doc! { "_id": &key.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.status, "failed");
        assert!(
            updated
                .error_message
                .as_deref()
                .is_some_and(|m| m.contains("401"))
        );
    }

    #[tokio::test]
    async fn provider_refresh_http_errors_and_partial_success_contain_diagnostics() {
        use tracing::instrument::WithSubscriber;
        let db = connect_test_database("provider_diagnostic_containment")
            .await
            .unwrap();
        let encryption_keys = test_encryption_keys();
        let secret = "distinctive-refresh-body-secret-527bc76";
        for (status, body, terminal) in [
            (
                axum::http::StatusCode::BAD_REQUEST,
                serde_json::json!({"error":"invalid_grant","error_description":secret,"refresh_token":secret}),
                true,
            ),
            (
                axum::http::StatusCode::OK,
                serde_json::json!({"code":99991663,"msg":secret,"access_token":secret}),
                true,
            ),
            (
                axum::http::StatusCode::OK,
                serde_json::json!({"access_token":{"secret":secret},"refresh_token":secret}),
                false,
            ),
        ] {
            let (token_url, _server) = spawn_token_server(body, status).await;
            let provider_id = Uuid::new_v4().to_string();
            let provider =
                make_test_provider(&provider_id, &token_url, Some(b"fixture-client"), None).await;
            db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
                .insert_one(provider)
                .await
                .unwrap();
            let key = insert_pending_user_api_key(&db, &provider_id, None, None).await;
            let capture = tempfile::NamedTempFile::new().unwrap();
            let writer = capture.reopen().unwrap();
            let subscriber = tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_max_level(tracing::Level::DEBUG)
                .with_writer(move || writer.try_clone().unwrap())
                .finish();
            let error = super::refresh_user_api_key_in_place(&db, &encryption_keys, &key, None)
                .with_subscriber(subscriber)
                .await
                .expect_err("provider fixture must fail");
            assert!(!format!("{error:?}").contains(secret));
            assert!(!error.to_string().contains(secret));
            let response = axum::response::IntoResponse::into_response(error);
            let response_body = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            assert!(
                !String::from_utf8_lossy(&response_body).contains(secret),
                "credential body reached the HTTP error response"
            );
            let stored = db
                .collection::<UserApiKey>(USER_API_KEYS)
                .find_one(doc! {"_id":&key.id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(stored.status, if terminal { "failed" } else { "active" });
            assert!(
                !stored
                    .error_message
                    .as_deref()
                    .unwrap_or_default()
                    .contains(secret)
            );
            let logs = std::fs::read_to_string(capture.path()).unwrap();
            assert!(
                !logs.contains(secret),
                "credential body reached diagnostics"
            );
        }
    }

    #[tokio::test]
    async fn refresh_user_api_key_in_place_leaves_key_active_on_5xx() {
        // A transient IdP 5xx must NOT mark the credential terminally
        // failed — the refresh token is still valid and the next attempt
        // should retry. Otherwise a momentary provider outage (amplified
        // by the proactive sweep) would force the user to re-authorize.
        let Some(db) = connect_test_database("refresh_in_place_5xx_transient").await else {
            eprintln!("skipping refresh_user_api_key_in_place test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let (token_url, _server) = spawn_token_server(
            serde_json::json!({"error": "temporarily_unavailable"}),
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        )
        .await;

        let provider_id = Uuid::new_v4().to_string();
        let provider =
            make_test_provider(&provider_id, &token_url, Some(b"admin-client-id"), None).await;
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        let key = insert_pending_user_api_key(&db, &provider_id, None, None).await;

        let err = super::refresh_user_api_key_in_place(&db, &encryption_keys, &key, None)
            .await
            .expect_err("expected transient Err on 5xx");
        assert!(matches!(err, AppError::Internal(_)));

        // Key must remain "active" (not "failed") so a later retry recovers.
        let updated = db
            .collection::<UserApiKey>(USER_API_KEYS)
            .find_one(doc! { "_id": &key.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            updated.status, "active",
            "a transient 5xx must not terminally fail the credential"
        );
    }

    #[tokio::test]
    async fn refresh_user_api_key_in_place_handles_lark_json_body_and_code_error() {
        // Lark / Feishu specifics:
        //   1. Refresh request must be JSON body, not form-encoded.
        //   2. Provider returns HTTP 200 with `{code: <non-zero>, msg: ...}`
        //      on failure (not the standard 4xx body).
        // Verify the function correctly writes `status: "failed"` instead
        // of falling through to a missing-access_token error.
        let Some(db) = connect_test_database("refresh_in_place_lark_code_err").await else {
            eprintln!("skipping refresh_user_api_key_in_place test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        // Lark-flavored error: HTTP 200 + nonzero code.
        let (token_url, _server) = spawn_token_server(
            serde_json::json!({
                "code": 99991663,
                "msg": "distinctive-lark-refresh-secret-94da42",
                "refresh_token": "distinctive-lark-refresh-secret-94da42",
                "data": null,
            }),
            axum::http::StatusCode::OK,
        )
        .await;

        let provider_id = Uuid::new_v4().to_string();
        // slug = "lark" triggers `uses_json_oauth_token_exchange`, exercising
        // the JSON-body code path that legacy `refresh_oauth_token` lacks.
        let mut provider = make_test_provider(
            &provider_id,
            &token_url,
            Some(b"lark-client-id"),
            Some(b"lark-client-secret"),
        )
        .await;
        provider.slug = "lark".to_string();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        let key = insert_pending_user_api_key(&db, &provider_id, None, None).await;

        let err = super::refresh_user_api_key_in_place(&db, &encryption_keys, &key, None)
            .await
            .expect_err("Lark non-zero code response should error");
        assert!(matches!(err, AppError::Internal(_)));

        let updated = db
            .collection::<UserApiKey>(USER_API_KEYS)
            .find_one(doc! { "_id": &key.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            updated.status, "failed",
            "Lark code-error must mark the key as failed so the wizard exits"
        );
        assert!(
            updated
                .error_message
                .as_deref()
                .is_some_and(|m| m.contains("lark_app_ticket_invalid")
                    && !m.contains("distinctive-lark-refresh-secret-94da42")),
            "error_message must contain only safe classification, got {:?}",
            updated.error_message
        );
    }

    #[tokio::test]
    async fn refresh_user_api_key_in_place_preserves_refresh_token_when_provider_omits_it() {
        // Some providers don't rotate refresh_tokens on every refresh
        // (e.g. they only issue a new one when the old one is near
        // expiry). Verify the function keeps the existing refresh_token
        // in that case instead of nulling it out.
        let Some(db) = connect_test_database("refresh_in_place_keeps_old_refresh").await else {
            eprintln!("skipping refresh_user_api_key_in_place test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let (token_url, _server) = spawn_token_server(
            // Response omits refresh_token entirely — standard OAuth behavior.
            serde_json::json!({
                "access_token": "new-access",
                "expires_in": 3600,
            }),
            axum::http::StatusCode::OK,
        )
        .await;

        let provider_id = Uuid::new_v4().to_string();
        let provider =
            make_test_provider(&provider_id, &token_url, Some(b"admin-client-id"), None).await;
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        let key = insert_pending_user_api_key(&db, &provider_id, None, None).await;
        let original_rt_encrypted = key.refresh_token_encrypted.clone().unwrap();

        let refreshed = super::refresh_user_api_key_in_place(&db, &encryption_keys, &key, None)
            .await
            .expect("refresh should succeed");

        // Access token rotated to the new value.
        let access_bytes =
            crate::services::credential_record_service::CredentialRecord::key(&refreshed)
                .decrypt(
                    &encryption_keys,
                    "access_token_encrypted",
                    refreshed.access_token_encrypted.as_ref().unwrap(),
                )
                .await
                .unwrap()
                .to_vec();
        assert_eq!(String::from_utf8(access_bytes).unwrap(), "new-access");

        // Refresh token preserved (provider didn't issue a new one).
        let restored_rt = refreshed.refresh_token_encrypted.clone().unwrap();
        let stored_plain = crate::services::credential_record_service::CredentialRecord::key(&key)
            .decrypt(
                &encryption_keys,
                "refresh_token_encrypted",
                &original_rt_encrypted,
            )
            .await
            .unwrap();
        let restored_plain =
            crate::services::credential_record_service::CredentialRecord::key(&refreshed)
                .decrypt(&encryption_keys, "refresh_token_encrypted", &restored_rt)
                .await
                .unwrap();
        assert_eq!(
            stored_plain, restored_plain,
            "refresh_token must be preserved when provider omits it from the response"
        );
    }

    #[tokio::test]
    async fn refresh_user_api_key_in_place_errors_when_refresh_token_missing() {
        let Some(db) = connect_test_database("refresh_in_place_no_refresh").await else {
            eprintln!("skipping refresh_user_api_key_in_place test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let provider_id = Uuid::new_v4().to_string();
        let provider = make_test_provider(
            &provider_id,
            "http://127.0.0.1:0/token",
            Some(b"admin-client-id"),
            None,
        )
        .await;
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        let now = Utc::now();
        let key_id = Uuid::new_v4().to_string();
        let owner = Uuid::new_v4().to_string();
        let key = UserApiKey {
            secret_context_versions: Default::default(),
            oauth_app_observation: None,
            credential_source: None,
            id: key_id.clone(),
            user_id: owner.clone(),
            label: "no-refresh-token".to_string(),
            credential_type: "oauth2".to_string(),
            credential_encrypted: None,
            access_token_encrypted: Some(
                fixtures::key(&key_id, &owner, "access_token_encrypted", b"a").await,
            ),
            refresh_token_encrypted: None, // ← missing on purpose
            token_scopes: None,
            expires_at: None,
            provider_config_id: Some(provider_id.clone()),
            connection_id: Some(Uuid::new_v4().to_string()),
            oauth_attempt_nonce: None,
            user_oauth_client_id_encrypted: None,
            user_oauth_client_secret_encrypted: None,
            status: "active".to_string(),
            last_used_at: None,
            last_authorized_at: None,
            error_message: None,
            source: Some("user_created".to_string()),
            source_id: None,
            created_at: now,
            updated_at: now,
            credential_epoch: 1,
        };
        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(&key)
            .await
            .unwrap();

        let err = super::refresh_user_api_key_in_place(&db, &encryption_keys, &key, None)
            .await
            .expect_err("missing refresh_token should error");
        assert!(matches!(err, AppError::Internal(ref m) if m.contains("refresh_token")));
    }

    #[test]
    fn telegram_identity_metadata_includes_all_optional_fields_when_present() {
        let data = TelegramLoginData {
            id: 99999,
            first_name: "Alice".to_string(),
            last_name: Some("Smith".to_string()),
            username: Some("alice_bot".to_string()),
            photo_url: Some("https://t.me/photo.jpg".to_string()),
            auth_date: Utc::now().timestamp(),
            hash: "abcdef".to_string(),
        };
        let metadata = build_telegram_identity_metadata(&data);
        assert_eq!(metadata.get("telegram_user_id"), Some(&"99999".to_string()));
        assert_eq!(metadata.get("first_name"), Some(&"Alice".to_string()));
        assert_eq!(metadata.get("last_name"), Some(&"Smith".to_string()));
        assert_eq!(metadata.get("username"), Some(&"alice_bot".to_string()));
        assert_eq!(
            metadata.get("photo_url"),
            Some(&"https://t.me/photo.jpg".to_string())
        );
    }

    #[test]
    fn normalize_telegram_bot_api_key_rejects_empty() {
        let err = normalize_telegram_bot_api_key("").expect_err("empty should be rejected");
        assert!(err.to_string().contains("empty"));
    }

    #[test]
    fn normalize_telegram_bot_api_key_rejects_double_dots() {
        let err = normalize_telegram_bot_api_key("123:ABC..DEF")
            .expect_err("double dots should be rejected");
        assert!(err.to_string().contains("invalid characters"));
    }

    #[test]
    fn ensure_additional_scopes_supported_allows_empty_for_api_key() {
        let provider = make_provider("api_key");
        assert!(ensure_additional_scopes_supported(&provider, &[]).is_ok());
    }

    #[test]
    fn parse_additional_scopes_accepts_tilde_and_star() {
        let scopes = parse_additional_scopes(Some("read~all,write*")).unwrap();
        assert_eq!(scopes, vec!["read~all".to_string(), "write*".to_string()]);
    }

    #[test]
    fn merge_scopes_dedup_is_case_sensitive() {
        let defaults = vec!["OpenID".to_string()];
        let extras = vec!["openid".to_string()];
        let merged = merge_scopes(Some(&defaults), &extras);
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn build_telegram_identity_update_doc_sets_status_to_active() {
        let metadata = HashMap::new();
        let doc = build_telegram_identity_update_doc(&metadata, Utc::now()).unwrap();
        assert_eq!(doc.get_str("status").unwrap(), "active");
        assert!(doc.get("updated_at").is_some());
    }

    #[test]
    fn ensure_additional_scopes_supported_rejects_telegram_widget() {
        let provider = make_provider("telegram_widget");
        let err = ensure_additional_scopes_supported(&provider, &["scope".to_string()])
            .expect_err("telegram_widget should reject scopes");
        assert!(err.to_string().contains("does not support OAuth scopes"));
    }

    // ───────────────────────────────────────────────────────────────────
    // Integration tests: get_active_token, list_user_tokens,
    // disconnect_provider, store_api_key (additional coverage)
    // ───────────────────────────────────────────────────────────────────
    use crate::models::user_provider_token::COLLECTION_NAME as USER_PROVIDER_TOKENS;

    /// Helper: insert a UserProviderToken directly into the DB for test setup.
    async fn insert_test_token(db: &mongodb::Database, token: &UserProviderToken) {
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(token)
            .await
            .expect("insert test token");
    }

    /// Helper: build an api_key-type token with encrypted key, ready for DB insert.
    async fn make_api_key_token(
        user_id: &str,
        provider_id: &str,
        api_key_value: &str,
        status: &str,
    ) -> UserProviderToken {
        let now = Utc::now();
        let id = Uuid::new_v4().to_string();
        let encrypted =
            fixtures::token(&id, user_id, "api_key_encrypted", api_key_value.as_bytes()).await;
        UserProviderToken {
            secret_context_versions: Default::default(),
            id,
            user_id: user_id.to_string(),
            provider_config_id: provider_id.to_string(),
            connection_id: None,
            credential_user_id: None,
            token_type: "api_key".to_string(),
            access_token_encrypted: None,
            refresh_token_encrypted: None,
            token_scopes: None,
            expires_at: None,
            api_key_encrypted: Some(encrypted),
            status: status.to_string(),
            state_version: 1,
            last_refreshed_at: None,
            last_used_at: None,
            error_message: None,
            label: Some("test-api-key".to_string()),
            metadata: None,
            gateway_url: None,
            created_at: now,
            updated_at: now,
        }
    }

    /// Helper: build an oauth2-type token with encrypted access token.
    async fn make_oauth_token(
        user_id: &str,
        provider_id: &str,
        access_token: &str,
        status: &str,
        expires_at: Option<chrono::DateTime<Utc>>,
    ) -> UserProviderToken {
        let now = Utc::now();
        let id = Uuid::new_v4().to_string();
        let access_enc = fixtures::token(
            &id,
            user_id,
            "access_token_encrypted",
            access_token.as_bytes(),
        )
        .await;
        UserProviderToken {
            secret_context_versions: Default::default(),
            id,
            user_id: user_id.to_string(),
            provider_config_id: provider_id.to_string(),
            connection_id: None,
            credential_user_id: None,
            token_type: "oauth2".to_string(),
            access_token_encrypted: Some(access_enc),
            refresh_token_encrypted: None,
            token_scopes: Some("openid".to_string()),
            expires_at,
            api_key_encrypted: None,
            status: status.to_string(),
            state_version: 1,
            last_refreshed_at: None,
            last_used_at: None,
            error_message: None,
            label: None,
            metadata: None,
            gateway_url: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[tokio::test]
    async fn legacy_provider_token_refresh_is_single_flight_across_replicas() {
        crate::test_utils::init_test_audit_chain_hmac_key();
        let Some(db) = connect_test_database("legacy_refresh_single_flight").await else {
            eprintln!("skipping legacy OAuth single-flight test: no local MongoDB available");
            return;
        };
        let encryption_keys = Arc::new(test_encryption_keys());
        let (token_url, _server, requests, request_started, release_response) =
            spawn_counting_token_server(serde_json::json!({
                "access_token": "fresh-legacy-access",
                "refresh_token": "rotated-legacy-refresh",
                "expires_in": 3600,
            }))
            .await;
        let provider_id = Uuid::new_v4().to_string();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(
                make_test_provider(
                    &provider_id,
                    &token_url,
                    Some(b"client-id"),
                    Some(b"client-secret"),
                )
                .await,
            )
            .await
            .unwrap();
        let user_id = Uuid::new_v4().to_string();
        let mut token = make_oauth_token(
            &user_id,
            &provider_id,
            "stale-legacy-access",
            "active",
            Some(Utc::now() - Duration::minutes(1)),
        )
        .await;
        token.refresh_token_encrypted = Some(
            fixtures::token(
                &token.id,
                &token.user_id,
                "refresh_token_encrypted",
                b"legacy-refresh-token",
            )
            .await,
        );
        insert_test_token(&db, &token).await;
        let first_runtime = refresh_runtime("pod-a");
        let contender_observed = Arc::new(Notify::new());
        let second_runtime =
            refresh_runtime("pod-b").with_contender_observer(contender_observed.clone());

        let first_db = db.clone();
        let first_encryption_keys = encryption_keys.clone();
        let first_token = token.clone();
        let first = tokio::spawn(async move {
            super::refresh_provider_token_with_runtime(
                &first_db,
                &first_encryption_keys,
                &first_token,
                &first_runtime,
            )
            .await
        });
        request_started.notified().await;

        let second_db = db.clone();
        let second_encryption_keys = encryption_keys.clone();
        let second_token = token.clone();
        let second = tokio::spawn(async move {
            super::refresh_provider_token_with_runtime(
                &second_db,
                &second_encryption_keys,
                &second_token,
                &second_runtime,
            )
            .await
        });
        contender_observed.notified().await;
        release_response.notify_one();
        let (first, second) = tokio::join!(first, second);
        let first = first.expect("winner task").expect("first replica refresh");
        let second = second
            .expect("contender task")
            .expect("second replica refresh");
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert_eq!(first.as_str(), "fresh-legacy-access");
        assert_eq!(second.as_str(), "fresh-legacy-access");
    }

    #[tokio::test]
    async fn stale_legacy_refresh_cannot_overwrite_reauthorized_token() {
        let Some(db) = connect_test_database("legacy_refresh_replacement_fence").await else {
            eprintln!("skipping legacy OAuth replacement-fence test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let (token_url, _server) = spawn_token_server(
            serde_json::json!({
                "access_token": "stale-holder-access",
                "refresh_token": "stale-holder-refresh",
                "expires_in": 3600,
            }),
            axum::http::StatusCode::OK,
        )
        .await;
        let provider_id = Uuid::new_v4().to_string();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(
                make_test_provider(
                    &provider_id,
                    &token_url,
                    Some(b"client-id"),
                    Some(b"client-secret"),
                )
                .await,
            )
            .await
            .unwrap();
        let user_id = Uuid::new_v4().to_string();
        let mut stale = make_oauth_token(
            &user_id,
            &provider_id,
            "stale-access",
            "active",
            Some(Utc::now() - Duration::minutes(1)),
        )
        .await;
        stale.refresh_token_encrypted = Some(
            fixtures::token(
                &stale.id,
                &stale.user_id,
                "refresh_token_encrypted",
                b"stale-refresh",
            )
            .await,
        );
        insert_test_token(&db, &stale).await;
        let replacement_access = fixtures::token(
            &stale.id,
            &stale.user_id,
            "access_token_encrypted",
            b"replacement-access",
        )
        .await;
        let replacement_refresh = fixtures::token(
            &stale.id,
            &stale.user_id,
            "refresh_token_encrypted",
            b"replacement-refresh",
        )
        .await;
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .update_one(
                doc! { "_id": &stale.id },
                vec![doc! { "$set": {
                    "access_token_encrypted": bson::Binary {
                        subtype: bson::spec::BinarySubtype::Generic,
                        bytes: replacement_access,
                    },
                    "refresh_token_encrypted": bson::Binary {
                        subtype: bson::spec::BinarySubtype::Generic,
                        bytes: replacement_refresh,
                    },
                    "state_version": {
                        "$add": [{ "$ifNull": ["$state_version", 0_i64] }, 1_i64]
                    },
                    "updated_at": bson::DateTime::from_chrono(Utc::now() + Duration::seconds(1)),
                }}],
            )
            .await
            .unwrap();

        let error = crate::services::oauth_flow::refresh_oauth_token(&db, &encryption_keys, &stale)
            .await
            .expect_err("stale legacy provider result must be discarded");
        assert!(
            matches!(error, AppError::Conflict(_)),
            "expected stale-write conflict, got {error:?}"
        );
        let stored = db
            .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .find_one(doc! { "_id": &stale.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.state_version, 2);
        let access = crate::services::credential_record_service::CredentialRecord::token(&stored)
            .decrypt(
                &encryption_keys,
                "access_token_encrypted",
                stored.access_token_encrypted.as_ref().unwrap(),
            )
            .await
            .unwrap()
            .to_vec();
        assert_eq!(access, b"replacement-access");
    }

    // --- get_active_token tests ---

    #[tokio::test]
    async fn get_active_token_returns_decrypted_api_key() {
        let Some(db) = connect_test_database("ut_svc_get_active_api_key").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();

        let token = make_api_key_token(&user_id, &provider_id, "sk-secret-123", "active").await;
        insert_test_token(&db, &token).await;

        let result = super::get_active_token(&db, &enc, &user_id, &provider_id, None)
            .await
            .expect("should return decrypted token");

        let _: &zeroize::Zeroizing<String> = result.api_key.as_ref().unwrap();
        assert!(!format!("{result:?} {result:#?}").contains("sk-secret-123"));
        assert_eq!(result.token_type, "api_key");
        assert_eq!(
            result.api_key.as_ref().map(|s| s.as_str()),
            Some("sk-secret-123")
        );
        assert!(result.access_token.is_none());
    }

    #[tokio::test]
    async fn get_active_token_returns_decrypted_oauth2_token() {
        let Some(db) = connect_test_database("ut_svc_get_active_oauth2").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();

        // Token that expires far in the future (no refresh needed)
        let far_future = Utc::now() + Duration::hours(24);
        let token = make_oauth_token(
            &user_id,
            &provider_id,
            "access-token-xyz",
            "active",
            Some(far_future),
        )
        .await;
        insert_test_token(&db, &token).await;

        let result = super::get_active_token(&db, &enc, &user_id, &provider_id, None)
            .await
            .expect("should return decrypted token");

        assert_eq!(result.token_type, "oauth2");
        assert_eq!(
            result.access_token.as_ref().map(|s| s.as_str()),
            Some("access-token-xyz")
        );
        assert!(result.api_key.is_none());
    }

    #[tokio::test]
    async fn get_active_token_updates_last_used_at() {
        let Some(db) = connect_test_database("ut_svc_get_active_last_used").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();

        let token = make_api_key_token(&user_id, &provider_id, "key-abc", "active").await;
        let token_id = token.id.clone();
        assert!(token.last_used_at.is_none());
        insert_test_token(&db, &token).await;

        let _ = super::get_active_token(&db, &enc, &user_id, &provider_id, None)
            .await
            .unwrap();

        // Verify last_used_at was set in the DB
        let updated = db
            .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .find_one(doc! { "_id": &token_id })
            .await
            .unwrap()
            .unwrap();
        assert!(
            updated.last_used_at.is_some(),
            "last_used_at should be set after get_active_token"
        );
    }

    #[tokio::test]
    async fn get_active_token_finds_expired_status_tokens() {
        // get_active_token queries for status in ["active", "expired"]
        let Some(db) = connect_test_database("ut_svc_get_active_expired_status").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();

        let token = make_api_key_token(&user_id, &provider_id, "key-expired", "expired").await;
        insert_test_token(&db, &token).await;

        let result = super::get_active_token(&db, &enc, &user_id, &provider_id, None)
            .await
            .expect("should find expired-status token");
        assert_eq!(
            result.api_key.as_ref().map(|s| s.as_str()),
            Some("key-expired")
        );
    }

    #[tokio::test]
    async fn get_active_token_not_found_for_revoked() {
        let Some(db) = connect_test_database("ut_svc_get_active_revoked").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();

        let token = make_api_key_token(&user_id, &provider_id, "key-revoked", "revoked").await;
        insert_test_token(&db, &token).await;

        let result = super::get_active_token(&db, &enc, &user_id, &provider_id, None).await;
        assert!(result.is_err(), "should not find revoked token");
        assert!(matches!(result.unwrap_err(), AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn get_active_token_not_found_when_empty() {
        let Some(db) = connect_test_database("ut_svc_get_active_empty").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();

        let result = super::get_active_token(&db, &enc, &user_id, &provider_id, None).await;
        assert!(result.is_err(), "should return NotFound");
        assert!(matches!(result.unwrap_err(), AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn get_active_token_rejects_unknown_token_type() {
        let Some(db) = connect_test_database("ut_svc_get_active_unknown_type").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();

        let now = Utc::now();
        let token = UserProviderToken {
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            user_id: user_id.clone(),
            provider_config_id: provider_id.clone(),
            connection_id: None,
            credential_user_id: None,
            token_type: "unknown_type".to_string(),
            access_token_encrypted: None,
            refresh_token_encrypted: None,
            token_scopes: None,
            expires_at: None,
            api_key_encrypted: None,
            status: "active".to_string(),
            state_version: 1,
            last_refreshed_at: None,
            last_used_at: None,
            error_message: None,
            label: None,
            metadata: None,
            gateway_url: None,
            created_at: now,
            updated_at: now,
        };
        insert_test_token(&db, &token).await;

        let result = super::get_active_token(&db, &enc, &user_id, &provider_id, None).await;
        assert!(result.is_err(), "unknown token_type should error");
        let err = result.unwrap_err();
        assert!(matches!(err, AppError::Internal(_)));
        assert!(err.to_string().contains("Unknown token type"));
    }

    // --- list_user_tokens tests ---

    #[tokio::test]
    async fn list_user_tokens_returns_empty_for_new_user() {
        let Some(db) = connect_test_database("ut_svc_list_empty").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = Uuid::new_v4().to_string();
        let result = super::list_user_tokens(&db, &user_id).await.unwrap();
        assert!(result.is_empty());
    }

    #[tokio::test]
    async fn list_user_tokens_returns_active_tokens_with_provider_info() {
        let Some(db) = connect_test_database("ut_svc_list_with_provider").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();

        // Insert a provider config
        let mut provider = make_provider("api_key");
        provider.id = provider_id.clone();
        provider.name = "Anthropic".to_string();
        provider.slug = "anthropic".to_string();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        // Insert an active token
        let token = make_api_key_token(&user_id, &provider_id, "key-123", "active").await;
        insert_test_token(&db, &token).await;

        let result = super::list_user_tokens(&db, &user_id).await.unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].provider_name, "Anthropic");
        assert_eq!(result[0].provider_slug, "anthropic");
        assert_eq!(result[0].status, "active");
        assert_eq!(result[0].token_type, "api_key");
        assert_eq!(result[0].label.as_deref(), Some("test-api-key"));
    }

    #[tokio::test]
    async fn list_user_tokens_excludes_revoked_tokens() {
        let Some(db) = connect_test_database("ut_svc_list_excludes_revoked").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();

        let active_token = make_api_key_token(&user_id, &provider_id, "active-key", "active").await;
        insert_test_token(&db, &active_token).await;

        let provider_id_2 = Uuid::new_v4().to_string();
        let revoked_token =
            make_api_key_token(&user_id, &provider_id_2, "revoked-key", "revoked").await;
        insert_test_token(&db, &revoked_token).await;

        let result = super::list_user_tokens(&db, &user_id).await.unwrap();
        assert_eq!(result.len(), 1, "revoked token should be excluded");
        assert_eq!(result[0].provider_config_id, provider_id);
    }

    #[tokio::test]
    async fn list_user_tokens_handles_missing_provider_gracefully() {
        let Some(db) = connect_test_database("ut_svc_list_missing_provider").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();

        // Insert token but NO provider config
        let token = make_api_key_token(&user_id, &provider_id, "orphan-key", "active").await;
        insert_test_token(&db, &token).await;

        let result = super::list_user_tokens(&db, &user_id).await.unwrap();
        assert_eq!(result.len(), 1);
        // Falls back to "Unknown" when provider is missing
        assert_eq!(result[0].provider_name, "Unknown");
        assert_eq!(result[0].provider_slug, "unknown");
    }

    #[tokio::test]
    async fn list_user_tokens_multiple_providers_batch_resolved() {
        let Some(db) = connect_test_database("ut_svc_list_multi_providers").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = Uuid::new_v4().to_string();

        // Create two providers
        let pid1 = Uuid::new_v4().to_string();
        let mut p1 = make_provider("api_key");
        p1.id = pid1.clone();
        p1.slug = "provider-alpha".to_string();
        p1.name = "Alpha".to_string();

        let pid2 = Uuid::new_v4().to_string();
        let mut p2 = make_provider("api_key");
        p2.id = pid2.clone();
        p2.slug = "provider-beta".to_string();
        p2.name = "Beta".to_string();

        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&p1)
            .await
            .unwrap();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&p2)
            .await
            .unwrap();

        let t1 = make_api_key_token(&user_id, &pid1, "k1", "active").await;
        let t2 = make_api_key_token(&user_id, &pid2, "k2", "active").await;
        insert_test_token(&db, &t1).await;
        insert_test_token(&db, &t2).await;

        let result = super::list_user_tokens(&db, &user_id).await.unwrap();
        assert_eq!(result.len(), 2);
        let slugs: Vec<&str> = result.iter().map(|s| s.provider_slug.as_str()).collect();
        assert!(slugs.contains(&"provider-alpha"));
        assert!(slugs.contains(&"provider-beta"));
    }

    // --- provider-token claim tests ---

    #[tokio::test]
    async fn claim_provider_token_returns_preimage_and_clears_stored_secrets() {
        let Some(db) = connect_test_database("ut_svc_disconnect_revoke").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();

        let token = make_api_key_token(&user_id, &provider_id, "key-to-revoke", "active").await;
        let token_id = token.id.clone();
        insert_test_token(&db, &token).await;

        let claimed = super::claim_provider_token_by_id(&db, &user_id, &token_id)
            .await
            .expect("claim should succeed")
            .expect("token should be claimable");
        assert!(claimed.api_key_encrypted.is_some());

        // Verify token status is now "revoked" and credentials are cleared
        let updated = db
            .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .find_one(doc! { "_id": &token_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.status, "revoked");
        assert!(
            updated.api_key_encrypted.is_none(),
            "encrypted key should be cleared"
        );
        assert!(updated.access_token_encrypted.is_none());
        assert!(updated.refresh_token_encrypted.is_none());
    }

    #[tokio::test]
    async fn claim_provider_token_is_single_use() {
        let Some(db) = connect_test_database("ut_svc_disconnect_not_found").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();
        let token = make_api_key_token(&user_id, &provider_id, "key", "active").await;
        let token_id = token.id.clone();
        insert_test_token(&db, &token).await;

        assert!(
            super::claim_provider_token_by_id(&db, &user_id, &token_id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            super::claim_provider_token_by_id(&db, &user_id, &token_id)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn claim_provider_token_does_not_claim_callback_replacement() {
        let Some(db) = connect_test_database("ut_svc_disconnect_callback_replacement").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();
        let observed = make_api_key_token(&user_id, &provider_id, "old", "active").await;
        let observed_id = observed.id.clone();
        insert_test_token(&db, &observed).await;
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .delete_one(doc! { "_id": &observed_id })
            .await
            .unwrap();
        let replacement = make_api_key_token(&user_id, &provider_id, "fresh", "active").await;
        let replacement_id = replacement.id.clone();
        insert_test_token(&db, &replacement).await;

        assert!(
            super::claim_provider_token_by_id(&db, &user_id, &observed_id)
                .await
                .unwrap()
                .is_none()
        );
        let stored = db
            .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .find_one(doc! { "_id": replacement_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.status, "active");
        assert!(stored.api_key_encrypted.is_some());
    }

    // --- store_api_key + get_active_token round-trip ---

    #[tokio::test]
    async fn store_api_key_then_get_active_token_roundtrip() {
        let Some(db) = connect_test_database("ut_svc_store_then_get").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();

        let mut provider = make_provider("api_key");
        provider.id = provider_id.clone();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        super::store_api_key(
            &db,
            &enc,
            &user_id,
            &provider_id,
            "roundtrip-key",
            Some("RT"),
            None,
        )
        .await
        .unwrap();

        let result = super::get_active_token(&db, &enc, &user_id, &provider_id, None)
            .await
            .unwrap();
        assert_eq!(result.token_type, "api_key");
        assert_eq!(
            result.api_key.as_ref().map(|s| s.as_str()),
            Some("roundtrip-key")
        );
    }

    #[tokio::test]
    async fn store_api_key_with_gateway_url_roundtrip() {
        let Some(db) = connect_test_database("ut_svc_store_gateway_url").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();

        let mut provider = make_provider("api_key");
        provider.id = provider_id.clone();
        provider.requires_gateway_url = true;
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        let token = super::store_api_key(
            &db,
            &enc,
            &user_id,
            &provider_id,
            "gw-key",
            Some("OpenClaw"),
            Some("http://localhost:18789"),
        )
        .await
        .unwrap();

        assert_eq!(token.gateway_url.as_deref(), Some("http://localhost:18789"));
        assert_eq!(token.label.as_deref(), Some("OpenClaw"));
    }

    #[tokio::test]
    async fn store_api_key_rejects_empty_key() {
        let Some(db) = connect_test_database("ut_svc_store_empty_key").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();

        let mut provider = make_provider("api_key");
        provider.id = provider_id.clone();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        let err = super::store_api_key(&db, &enc, &user_id, &provider_id, "", None, None)
            .await
            .expect_err("empty key should be rejected");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn store_api_key_rejects_inactive_provider() {
        let Some(db) = connect_test_database("ut_svc_store_inactive_provider").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();

        let mut provider = make_provider("api_key");
        provider.id = provider_id.clone();
        provider.is_active = false;
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        let err = super::store_api_key(&db, &enc, &user_id, &provider_id, "key", None, None)
            .await
            .expect_err("inactive provider should be rejected");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    // --- peek_oauth_state tests ---

    #[tokio::test]
    async fn peek_oauth_state_returns_not_found_for_missing() {
        let Some(db) = connect_test_database("ut_svc_peek_state_missing").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let err = super::peek_oauth_state(&db, "nonexistent-state-id")
            .await
            .expect_err("should return error for missing state");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn store_api_key_creates_new_token_for_api_key_provider() {
        let Some(db) = connect_test_database("user_token_ext_store").await else {
            return;
        };
        let enc = test_encryption_keys();
        let provider_id = Uuid::new_v4().to_string();
        let mut provider = make_provider("api_key");
        provider.id = provider_id.clone();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        let user_id = Uuid::new_v4().to_string();
        let token = super::store_api_key(
            &db,
            &enc,
            &user_id,
            &provider_id,
            "test-key-value",
            Some("My Key"),
            None,
        )
        .await
        .unwrap();
        assert_eq!(token.status, "active");
        assert_eq!(token.token_type, "api_key");
        assert!(token.api_key_encrypted.is_some());
    }

    #[tokio::test]
    async fn store_api_key_rejects_oauth_provider_type() {
        let Some(db) = connect_test_database("user_token_ext_store_oauth").await else {
            return;
        };
        let enc = test_encryption_keys();
        let provider_id = Uuid::new_v4().to_string();
        let mut provider = make_provider("oauth2");
        provider.id = provider_id.clone();
        provider.authorization_url = Some("https://auth.example.com".to_string());
        provider.token_url = Some("https://auth.example.com/token".to_string());
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        let user_id = Uuid::new_v4().to_string();
        let err = super::store_api_key(&db, &enc, &user_id, &provider_id, "test-key", None, None)
            .await
            .expect_err("oauth provider should reject api_key store");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn store_api_key_updates_existing_token() {
        let Some(db) = connect_test_database("user_token_ext_store_update").await else {
            return;
        };
        let enc = test_encryption_keys();
        let provider_id = Uuid::new_v4().to_string();
        let mut provider = make_provider("api_key");
        provider.id = provider_id.clone();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        let user_id = Uuid::new_v4().to_string();
        let first =
            super::store_api_key(&db, &enc, &user_id, &provider_id, "first-key", None, None)
                .await
                .unwrap();
        let second = super::store_api_key(
            &db,
            &enc,
            &user_id,
            &provider_id,
            "second-key",
            Some("Updated"),
            None,
        )
        .await
        .unwrap();
        assert_eq!(first.id, second.id);
        assert_eq!(second.label.as_deref(), Some("Updated"));
        assert_eq!(second.state_version, first.state_version + 1);
    }

    /// Insert a UserApiKey with arbitrary `expires_at`, `connection_id`,
    /// and `credential_type` so the sweep query can be exercised against
    /// matching and non-matching rows.
    async fn insert_oauth_key_with(
        db: &mongodb::Database,
        provider_config_id: &str,
        credential_type: &str,
        status: &str,
        connection_id: Option<String>,
        expires_at: Option<chrono::DateTime<Utc>>,
        with_refresh_token: bool,
    ) -> UserApiKey {
        let now = Utc::now();
        let key_id = Uuid::new_v4().to_string();
        let owner = Uuid::new_v4().to_string();
        let refresh_enc = if with_refresh_token {
            Some(
                fixtures::key(
                    &key_id,
                    &owner,
                    "refresh_token_encrypted",
                    b"stored-refresh",
                )
                .await,
            )
        } else {
            None
        };
        let key = UserApiKey {
            secret_context_versions: Default::default(),
            oauth_app_observation: None,
            credential_source: None,
            id: key_id.clone(),
            user_id: owner.clone(),
            label: "sweep-key".to_string(),
            credential_type: credential_type.to_string(),
            credential_encrypted: None,
            access_token_encrypted: Some(
                fixtures::key(&key_id, &owner, "access_token_encrypted", b"stale").await,
            ),
            refresh_token_encrypted: refresh_enc,
            token_scopes: None,
            expires_at,
            provider_config_id: Some(provider_config_id.to_string()),
            connection_id,
            oauth_attempt_nonce: None,
            user_oauth_client_id_encrypted: None,
            user_oauth_client_secret_encrypted: None,
            status: status.to_string(),
            last_used_at: None,
            last_authorized_at: None,
            error_message: None,
            source: Some("user_created".to_string()),
            source_id: None,
            credential_epoch: 1,
            created_at: now,
            updated_at: now,
        };
        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(&key)
            .await
            .unwrap();
        key
    }

    #[tokio::test]
    async fn refresh_sweep_refreshes_only_expiring_matching_keys() {
        let Some(db) = connect_test_database("refresh_sweep_matches").await else {
            eprintln!("skipping refresh sweep test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let (token_url, _server) = spawn_token_server(
            serde_json::json!({
                "access_token": "fresh-access-token",
                "expires_in": 3600,
            }),
            axum::http::StatusCode::OK,
        )
        .await;

        let provider_id = Uuid::new_v4().to_string();
        let provider =
            make_test_provider(&provider_id, &token_url, Some(b"admin-client-id"), None).await;
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        let now = Utc::now();
        // Matches: expires in 5 min, well inside a 15-min window.
        let expiring = insert_oauth_key_with(
            &db,
            &provider_id,
            "oauth2",
            "active",
            Some(Uuid::new_v4().to_string()),
            Some(now + Duration::minutes(5)),
            true,
        )
        .await;
        // Skipped: expires in 2 hours, outside the window.
        let far_future = insert_oauth_key_with(
            &db,
            &provider_id,
            "oauth2",
            "active",
            Some(Uuid::new_v4().to_string()),
            Some(now + Duration::hours(2)),
            true,
        )
        .await;
        // Skipped: legacy row with no connection_id (lazy path handles it).
        let legacy = insert_oauth_key_with(
            &db,
            &provider_id,
            "oauth2",
            "active",
            None,
            Some(now - Duration::minutes(1)),
            true,
        )
        .await;
        // Skipped: non-oauth2 credential.
        let api_key_row = insert_oauth_key_with(
            &db,
            &provider_id,
            "api_key",
            "active",
            Some(Uuid::new_v4().to_string()),
            Some(now - Duration::minutes(1)),
            true,
        )
        .await;

        let report =
            super::refresh_expiring_oauth_keys(&db, &encryption_keys, Duration::minutes(15), None)
                .await
                .expect("sweep should succeed");
        assert_eq!(
            report.considered, 1,
            "only the in-window oauth2 key with a connection_id should be considered"
        );
        assert_eq!(report.refreshed, 1);
        assert_eq!(report.failed, 0);

        // The expiring key's access token was rotated.
        let updated = db
            .collection::<UserApiKey>(USER_API_KEYS)
            .find_one(doc! { "_id": &expiring.id })
            .await
            .unwrap()
            .unwrap();
        let bytes = crate::services::credential_record_service::CredentialRecord::key(&updated)
            .decrypt(
                &encryption_keys,
                "access_token_encrypted",
                updated.access_token_encrypted.as_ref().unwrap(),
            )
            .await
            .unwrap()
            .to_vec();
        assert_eq!(String::from_utf8(bytes).unwrap(), "fresh-access-token");

        // The other three were left untouched (still "stale").
        for id in [&far_future.id, &legacy.id, &api_key_row.id] {
            let row = db
                .collection::<UserApiKey>(USER_API_KEYS)
                .find_one(doc! { "_id": id })
                .await
                .unwrap()
                .unwrap();
            let bytes = crate::services::credential_record_service::CredentialRecord::key(&row)
                .decrypt(
                    &encryption_keys,
                    "access_token_encrypted",
                    row.access_token_encrypted.as_ref().unwrap(),
                )
                .await
                .unwrap()
                .to_vec();
            assert_eq!(String::from_utf8(bytes).unwrap(), "stale");
        }
    }

    #[tokio::test]
    async fn refresh_sweep_counts_failures_and_continues() {
        let Some(db) = connect_test_database("refresh_sweep_failures").await else {
            eprintln!("skipping refresh sweep test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        // Provider returns 401 → every refresh fails.
        let (token_url, _server) = spawn_token_server(
            serde_json::json!({"error": "invalid_grant"}),
            axum::http::StatusCode::UNAUTHORIZED,
        )
        .await;

        let provider_id = Uuid::new_v4().to_string();
        let provider =
            make_test_provider(&provider_id, &token_url, Some(b"admin-client-id"), None).await;
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();

        let now = Utc::now();
        let key_a = insert_oauth_key_with(
            &db,
            &provider_id,
            "oauth2",
            "active",
            Some(Uuid::new_v4().to_string()),
            Some(now - Duration::minutes(1)),
            true,
        )
        .await;
        let key_b = insert_oauth_key_with(
            &db,
            &provider_id,
            "oauth2",
            "active",
            Some(Uuid::new_v4().to_string()),
            Some(now - Duration::minutes(1)),
            true,
        )
        .await;

        let report =
            super::refresh_expiring_oauth_keys(&db, &encryption_keys, Duration::minutes(15), None)
                .await
                .expect("sweep itself should not error even when keys fail");
        assert_eq!(report.considered, 2);
        assert_eq!(report.refreshed, 0);
        assert_eq!(report.failed, 2, "both keys should be counted as failed");

        // Both keys persisted as failed (so they won't be retried forever
        // and the user can see they need to re-auth).
        for id in [&key_a.id, &key_b.id] {
            let row = db
                .collection::<UserApiKey>(USER_API_KEYS)
                .find_one(doc! { "_id": id })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.status, "failed");
        }

        let second =
            super::refresh_expiring_oauth_keys(&db, &encryption_keys, Duration::minutes(15), None)
                .await
                .expect("already-dead keys should be skipped on the next sweep");
        assert_eq!(second.considered, 0);
        assert_eq!(second.refreshed, 0);
        assert_eq!(second.failed, 0);
    }
}

#[cfg(test)]
#[test]
fn decrypted_provider_token_redaction_runs_without_mongodb() {
    let dummy = "nyx1955-dummy-provider-token";
    let value = DecryptedProviderToken {
        token_type: "oauth".into(),
        access_token: Some(dummy.to_owned().into()),
        api_key: Some(dummy.to_owned().into()),
    };
    assert!(!format!("{value:?} {value:#?}").contains(dummy));
}

#[cfg(test)]
crate::api_docs::secret_trait_tests::assert_not_impl!(DecryptedProviderToken, std::fmt::Display);
