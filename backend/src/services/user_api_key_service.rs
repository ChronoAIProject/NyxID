use super::service_history::mutation::{OAuthCompletion, update_oauth_key};
use chrono::Utc;
use futures::TryStreamExt;
use mongodb::bson::{self, doc};
use mongodb::{Database, options::ReturnDocument};
use uuid::Uuid;

use crate::crypto::aes::EncryptionKeys;
use crate::errors::{AppError, AppResult};
use crate::models::oauth_state::{COLLECTION_NAME as OAUTH_STATES, OAuthState};
use crate::models::user_api_key::{COLLECTION_NAME, UserApiKey, default_credential_epoch};
use crate::models::user_provider_token::{
    COLLECTION_NAME as USER_PROVIDER_TOKENS, UserProviderToken,
};
use crate::models::user_service::COLLECTION_NAME as USER_SERVICES;
use crate::services::agent_binding_service;
use crate::services::oauth_app_source::OAuthAppSource;

fn credential_epoch_add_expr() -> mongodb::bson::Document {
    doc! {
        "$add": [
            { "$ifNull": ["$credential_epoch", default_credential_epoch()] },
            1i64
        ]
    }
}

fn oauth_app_observation_expr(source: Option<OAuthAppSource>, now: bson::DateTime) -> bson::Bson {
    source.map_or(bson::Bson::Null, |source| {
        doc! {
            "source": source.as_str(),
            "credential_epoch": credential_epoch_add_expr(),
            "observed_at": now,
        }
        .into()
    })
}

/// Maximum credential length in bytes to prevent abuse.
const MAX_CREDENTIAL_LENGTH: usize = 8192;
pub(crate) const VALID_CREDENTIAL_TYPES: &[&str] = &[
    "api_key",
    "oauth2",
    "bearer",
    "basic",
    "ssh_certificate",
    "node_managed",
    // Google Cloud service-account JSON key. The durable secret (the key
    // file) is stored in `credential_encrypted`; the proxy mints a short-
    // lived Google access token from it via JWT-bearer and caches that in
    // `access_token_encrypted` (see `gcp_sa_service`).
    "gcp_service_account",
];
pub(crate) const VALID_STATUSES: &[&str] = &[
    "active",
    "expired",
    "revoked",
    "failed",
    "refresh_failed",
    "pending_auth",
];
const MAX_ERROR_MESSAGE_LENGTH: usize = 512;

pub struct CreateApiKeyParams<'a> {
    pub label: &'a str,
    pub credential_type: &'a str,
    pub credential: &'a str,
    pub access_token: Option<&'a str>,
    pub refresh_token: Option<&'a str>,
    pub token_scopes: Option<&'a str>,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    pub provider_config_id: Option<&'a str>,
    /// Per-add OAuth connection identifier. Set when this key is being
    /// minted as part of a fresh OAuth/device-code add (so the eventual
    /// callback can scope the token write to this key). `None` for
    /// non-OAuth keys (api_key / bearer / basic / ssh / node-managed).
    pub connection_id: Option<&'a str>,
    /// User-provided OAuth Custom App client_id for BYO providers
    /// (`credential_mode: "user"` — Lark, Feishu, Twitter/X). When
    /// supplied, encrypted into `UserApiKey.user_oauth_client_id_encrypted`
    /// so this connection's authorize / token-exchange / refresh paths
    /// resolve the client credentials from the key itself instead of
    /// `user_provider_credentials` (which is single-row per
    /// `(user, provider)` and can't represent multiple Custom Apps).
    /// Must be supplied together with `oauth_client_secret` or neither.
    pub oauth_client_id: Option<&'a str>,
    pub oauth_client_secret: Option<&'a str>,
    pub status: &'a str,
    pub source: Option<&'a str>,
    pub source_id: Option<&'a str>,
}

pub fn has_server_credential(api_key: &UserApiKey) -> bool {
    match api_key.credential_type.as_str() {
        // The minted access token is the injected credential; the SA key
        // in `credential_encrypted` is the durable seed it's minted from.
        "oauth2" | "gcp_service_account" => api_key
            .access_token_encrypted
            .as_ref()
            .is_some_and(|value| !value.is_empty()),
        "node_managed" | "ssh_certificate" => false,
        _ => api_key
            .credential_encrypted
            .as_ref()
            .is_some_and(|value| !value.is_empty()),
    }
}

/// List all API keys for a user (summary only, no decrypted values).
pub async fn list_api_keys(db: &mongodb::Database, user_id: &str) -> AppResult<Vec<UserApiKey>> {
    let keys: Vec<UserApiKey> =
        crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
            .find(doc! { "user_id": user_id })
            .sort(doc! { "created_at": -1 })
            .await?
            .try_collect()
            .await?;
    Ok(keys)
}

/// Get single API key by ID, verifying ownership.
pub async fn get_api_key(
    db: &mongodb::Database,
    user_id: &str,
    key_id: &str,
) -> AppResult<UserApiKey> {
    find_api_key(db, user_id, key_id)
        .await?
        .ok_or_else(|| AppError::NotFound("API key not found".to_string()))
}

/// Look up an API key without turning a missing child row into an error.
/// Aggregate management paths use this to keep a `UserService` recoverable
/// when a legacy `api_key_id` no longer resolves.
pub async fn find_api_key(
    db: &mongodb::Database,
    user_id: &str,
    key_id: &str,
) -> AppResult<Option<UserApiKey>> {
    Ok(
        crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
            .find_one(doc! { "_id": key_id, "user_id": user_id })
            .await?,
    )
}

/// Create a new API key with an encrypted credential.
pub async fn create_api_key(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    params: CreateApiKeyParams<'_>,
) -> AppResult<UserApiKey> {
    let api_key = build_api_key(encryption_keys, user_id, params).await?;
    crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
        .insert_one(&api_key)
        .await
        .map_err(super::api_key_mutation_service::map_transaction_error)?;
    Ok(api_key)
}

/// Build an encrypted API-key document without writing it.
pub async fn build_api_key(
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    params: CreateApiKeyParams<'_>,
) -> AppResult<UserApiKey> {
    build_api_key_with_id(
        encryption_keys,
        user_id,
        &Uuid::new_v4().to_string(),
        params,
    )
    .await
}

pub(crate) async fn build_api_key_with_id(
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    id: &str,
    params: CreateApiKeyParams<'_>,
) -> AppResult<UserApiKey> {
    if params.label.is_empty() || params.label.len() > 200 {
        return Err(AppError::ValidationError(
            "Label must be between 1 and 200 characters".to_string(),
        ));
    }

    if !VALID_CREDENTIAL_TYPES.contains(&params.credential_type) {
        return Err(AppError::ValidationError(format!(
            "Invalid credential_type '{}'. Valid: {}",
            params.credential_type,
            VALID_CREDENTIAL_TYPES.join(", ")
        )));
    }

    if !VALID_STATUSES.contains(&params.status) {
        return Err(AppError::ValidationError(format!(
            "Invalid status '{}'. Valid: {}",
            params.status,
            VALID_STATUSES.join(", ")
        )));
    }

    let access_token = params.access_token.or_else(|| {
        (params.credential_type == "oauth2" && !params.credential.is_empty())
            .then_some(params.credential)
    });
    let credential_value = if params.credential_type == "oauth2" {
        ""
    } else {
        params.credential
    };

    let mut versions = Default::default();
    let credential_encrypted = encrypt_optional_secret(
        encryption_keys,
        id,
        user_id,
        "credential_encrypted",
        credential_value,
        &mut versions,
    )
    .await?;
    let access_token_encrypted = encrypt_optional_secret(
        encryption_keys,
        id,
        user_id,
        "access_token_encrypted",
        access_token.unwrap_or(""),
        &mut versions,
    )
    .await?;
    let refresh_token_encrypted = encrypt_optional_secret(
        encryption_keys,
        id,
        user_id,
        "refresh_token_encrypted",
        params.refresh_token.unwrap_or(""),
        &mut versions,
    )
    .await?;

    // BYO Custom App credentials (Lark / Feishu / Twitter multi-connection).
    // Caller has already validated paired presence; we treat them as
    // independent optional secrets here so `None` rows simply skip the
    // field, preserving backward-compat with existing keys.
    match (params.oauth_client_id, params.oauth_client_secret) {
        (Some(_), None) | (None, Some(_)) => {
            return Err(AppError::ValidationError(
                "oauth_client_id and oauth_client_secret must be supplied together".to_string(),
            ));
        }
        _ => {}
    }
    let user_oauth_client_id_encrypted = encrypt_optional_secret(
        encryption_keys,
        id,
        user_id,
        "user_oauth_client_id_encrypted",
        params.oauth_client_id.unwrap_or(""),
        &mut versions,
    )
    .await?;
    let user_oauth_client_secret_encrypted = encrypt_optional_secret(
        encryption_keys,
        id,
        user_id,
        "user_oauth_client_secret_encrypted",
        params.oauth_client_secret.unwrap_or(""),
        &mut versions,
    )
    .await?;

    let now = Utc::now();

    // Durable OAuth-client provenance (fixes the "NyxID managed is advisory
    // only" gap): BYO creds present -> "byo"; an OAuth/device-code connection
    // minted without BYO creds is the platform/managed path -> "platform";
    // everything else (api_key, node-managed, ssh) -> None. Initiation and
    // reconnect read this to force the correct client and never fall through
    // "both"-mode precedence to a user's legacy provider-level BYO row.
    let credential_source: Option<String> = if params.oauth_client_id.is_some() {
        Some("byo".to_string())
    } else if matches!(params.credential_type, "oauth2" | "device_code")
        && params.connection_id.is_some()
    {
        Some("platform".to_string())
    } else {
        None
    };

    let api_key = UserApiKey {
        secret_context_versions: versions,
        oauth_app_observation: None,
        credential_source,
        id: id.to_string(),
        user_id: user_id.to_string(),
        label: params.label.to_string(),
        credential_type: params.credential_type.to_string(),
        credential_encrypted,
        access_token_encrypted,
        refresh_token_encrypted,
        token_scopes: params.token_scopes.map(str::to_string),
        expires_at: params.expires_at,
        provider_config_id: params.provider_config_id.map(str::to_string),
        connection_id: params.connection_id.map(str::to_string),
        oauth_attempt_nonce: None,
        user_oauth_client_id_encrypted,
        user_oauth_client_secret_encrypted,
        status: params.status.to_string(),
        last_used_at: None,
        last_authorized_at: None,
        error_message: None,
        source: Some(params.source.unwrap_or("user_created").to_string()),
        source_id: params.source_id.map(str::to_string),
        credential_epoch: default_credential_epoch(),
        created_at: now,
        updated_at: now,
    };

    Ok(api_key)
}

/// Insert a previously built API-key document, optionally in a caller-owned
/// transaction. Keeping construction separate lets multi-document mutations
/// encrypt and validate before any write occurs.
pub async fn insert_api_key_in_session(
    db: &Database,
    session: &mut crate::services::service_history::transaction::Transaction,
    api_key: &UserApiKey,
) -> AppResult<()> {
    let collection =
        crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME);
    collection
        .insert_one(api_key)
        .session(session)
        .await
        .map_err(super::api_key_mutation_service::map_transaction_error)?;
    Ok(())
}

/// Reuse or create the destination owner's copy of a live provider token.
pub async fn create_api_key_from_provider_token(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    label: &str,
    provider_config_id: &str,
    provider_token: &UserProviderToken,
) -> AppResult<UserApiKey> {
    if label.is_empty() || label.len() > 200 {
        return Err(AppError::ValidationError(
            "Label must be between 1 and 200 characters".to_string(),
        ));
    }

    use super::credential_record_service as records;
    let raw = db
        .collection::<bson::Document>(USER_PROVIDER_TOKENS)
        .find_one(doc! {"_id":&provider_token.id})
        .await?
        .ok_or_else(|| AppError::Conflict("Provider credential is no longer available".into()))?;
    let current: UserProviderToken = bson::from_document(raw.clone())
        .map_err(|_| AppError::Internal("Invalid provider credential storage".into()))?;
    // The caller's authorization/source snapshot must still be the source
    // being rebound. A model comparison is only a freshness check; raw BSON
    // remains the transaction's exact storage CAS evidence.
    if current.provider_config_id != provider_config_id
        || bson::to_document(&current)
            .map_err(|_| AppError::Internal("Invalid provider credential storage".into()))?
            != bson::to_document(provider_token)
                .map_err(|_| AppError::Internal("Invalid provider credential storage".into()))?
        || matches!(
            current.status.as_str(),
            "revoked" | "failed" | "refresh_failed"
        )
    {
        return Err(AppError::Conflict(
            "Provider credential changed before copying".into(),
        ));
    }
    let api_key = api_key_from_provider_token(
        encryption_keys,
        user_id,
        label,
        provider_config_id,
        provider_token,
    )
    .await?;
    let filter = records::exact_source_filter(USER_PROVIDER_TOKENS, &raw)?;
    let db = super::transaction_service::durable_database(db);
    let scoped_id = format!("{}:{user_id}", provider_token.id);
    let mut retried = false;
    loop {
        let use_scoped_id = retried || provider_token.user_id != user_id;
        let result =
            super::service_history::transaction::run_send(&db, &api_key, |session, key| {
                let db = db.clone();
                let filter = filter.clone();
                let source_owner = provider_token.user_id.clone();
                let token_id = provider_token.id.clone();
                let scoped_id = scoped_id.clone();
                Box::pin(async move {
                    let operation: AppResult<UserApiKey> = async {
                        // Writing the actual source contends with refresh/replacement/
                        // disconnect; snapshot reads plus an owner fence alone do not.
                        let source = db
                            .collection::<bson::Document>(USER_PROVIDER_TOKENS)
                            .update_one(filter, doc! {"$inc":{"credential_copy_fence":1_i64}})
                            .session(&mut **session)
                            .await?;
                        if source.matched_count != 1 {
                            return Err(AppError::Conflict(
                                "Provider credential changed while copying".into(),
                            ));
                        }
                        super::erasure_admission::credential_change_in_session(
                            &db,
                            &source_owner,
                            session,
                        )
                        .await?;
                        if source_owner != key.user_id {
                            super::erasure_admission::credential_change_in_session(
                                &db,
                                &key.user_id,
                                session,
                            )
                            .await?;
                        }
                        let collection =
                            super::service_history::collection::<UserApiKey>(&db, COLLECTION_NAME);
                        // Both legacy and owner-scoped copies must pass the same live
                        // source and owner fences, including on retry.
                        if let Some(existing) = collection
                            .find_one(doc! {
                                "user_id": &key.user_id,
                                "source": "user_created",
                                "source_id": {"$in": [&token_id, &scoped_id]},
                            })
                            .session(&mut *session)
                            .await?
                        {
                            return Ok(existing);
                        }
                        let mut copy = key.clone();
                        if use_scoped_id {
                            copy.source_id = Some(scoped_id);
                        }
                        collection.insert_one(&copy).session(&mut *session).await?;
                        Ok(copy)
                    }
                    .await;
                    super::api_key_mutation_service::transaction_result(operation)
                })
            })
            .await;
        match result {
            Err(error)
                if super::node_service::is_duplicate_key_on_index(
                    &error,
                    "source_1_source_id_1",
                ) =>
            {
                // E11000 aborts the transaction. Start a fresh snapshot to reuse
                // the winner or give the token owner a distinct ID if an older
                // cross-owner copy already holds the bare token ID.
                if retried {
                    return Err(AppError::Conflict(
                        "Provider credential copy already exists".into(),
                    ));
                }
                retried = true;
            }
            other => return other.map_err(super::api_key_mutation_service::map_transaction_error),
        }
    }
}

pub(crate) async fn api_key_from_provider_token(
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    label: &str,
    provider_config_id: &str,
    provider_token: &UserProviderToken,
) -> AppResult<UserApiKey> {
    let credential_type = provider_token_type_to_api_key_type(&provider_token.token_type)?;
    let now = Utc::now();
    let id = Uuid::new_v4().to_string();
    let mut versions = Default::default();
    use super::credential_record_service::{self as records, CredentialRecord};
    let source = CredentialRecord::token(provider_token);
    let credential_encrypted = records::rebind_optional(
        encryption_keys,
        &source,
        "api_key_encrypted",
        provider_token.api_key_encrypted.as_deref(),
        records::FieldDestination {
            collection: COLLECTION_NAME,
            record_id: &id,
            owner_id: user_id,
            field: "credential_encrypted",
        },
        &mut versions,
    )
    .await?;
    let access_token_encrypted = records::rebind_optional(
        encryption_keys,
        &source,
        "access_token_encrypted",
        provider_token.access_token_encrypted.as_deref(),
        records::FieldDestination {
            collection: COLLECTION_NAME,
            record_id: &id,
            owner_id: user_id,
            field: "access_token_encrypted",
        },
        &mut versions,
    )
    .await?;
    let refresh_token_encrypted = records::rebind_optional(
        encryption_keys,
        &source,
        "refresh_token_encrypted",
        provider_token.refresh_token_encrypted.as_deref(),
        records::FieldDestination {
            collection: COLLECTION_NAME,
            record_id: &id,
            owner_id: user_id,
            field: "refresh_token_encrypted",
        },
        &mut versions,
    )
    .await?;

    let api_key = UserApiKey {
        secret_context_versions: versions,
        oauth_app_observation: (credential_type == "oauth2").then(|| {
            OAuthAppSource::from_credential_owner(provider_token.credential_user_id.as_deref())
                .observation(default_credential_epoch())
        }),
        credential_source: None,
        id,
        user_id: user_id.to_string(),
        label: label.to_string(),
        credential_type: credential_type.to_string(),
        credential_encrypted,
        access_token_encrypted,
        refresh_token_encrypted,
        token_scopes: provider_token.token_scopes.clone(),
        expires_at: provider_token.expires_at,
        provider_config_id: Some(provider_config_id.to_string()),
        connection_id: provider_token.connection_id.clone(),
        oauth_attempt_nonce: None,
        user_oauth_client_id_encrypted: None,
        user_oauth_client_secret_encrypted: None,
        status: provider_token.status.clone(),
        last_used_at: provider_token.last_used_at,
        last_authorized_at: None,
        error_message: provider_token.error_message.clone(),
        source: Some("user_created".to_string()),
        source_id: Some(provider_token.id.clone()),
        credential_epoch: default_credential_epoch(),
        created_at: now,
        updated_at: now,
    };

    Ok(api_key)
}

/// Synchronize any provider-linked unified keys with the latest provider token state.
///
/// Legacy-only fan-out: this function operates on keys with no
/// `connection_id` (the pre-multi-connection storage model where a
/// single `(user, provider)` token is shared by every key for that
/// pair). Multi-connection keys (`connection_id: Some(uuid)`) own their
/// tokens directly on the `UserApiKey` row and are written by
/// [`write_oauth_tokens_to_key`] / refreshed by
/// [`crate::services::user_token_service::refresh_user_api_key_in_place`];
/// they must NOT be touched here, otherwise a legacy refresh on one
/// connection would clobber a sibling connection's independently-managed
/// token (the "B2" failure mode in the design doc).
pub async fn sync_provider_token_to_api_keys(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    provider_config_id: &str,
) -> AppResult<()> {
    sync_provider_token_to_api_keys_impl(
        db,
        encryption_keys,
        user_id,
        provider_config_id,
        None,
        false,
    )
    .await
}

/// Operational refresh is explicit: reconciliation and replacement callers keep normal capture.
pub async fn sync_refreshed_provider_token_to_api_keys(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    provider_config_id: &str,
) -> AppResult<()> {
    sync_provider_token_to_api_keys_impl(
        db,
        encryption_keys,
        user_id,
        provider_config_id,
        None,
        true,
    )
    .await
}

/// Fresh-authorization variant: identical to
/// [`sync_provider_token_to_api_keys`] but also stamps `last_authorized_at`
/// on each updated legacy key (NyxID#917). The wizard's manage-scopes
/// completion predicate polls for this stamp to advance, so legacy
/// (`connection_id: null`) OAuth callbacks must take this path or the
/// wizard hangs the full 5-minute timeout on every legacy re-auth.
///
/// Refresh-only sync paths (proxy lazy refresh, manual disconnect) must
/// continue calling the non-stamping wrapper: stamping there would let the
/// wizard falsely complete on a background refresh that the user didn't
/// initiate.
pub async fn sync_provider_token_to_api_keys_after_authorization(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    provider_config_id: &str,
) -> AppResult<()> {
    let authorized_at = bson::DateTime::from_chrono(Utc::now());
    sync_provider_token_to_api_keys_impl(
        db,
        encryption_keys,
        user_id,
        provider_config_id,
        Some(authorized_at),
        false,
    )
    .await
}

/// Rebind secrets without changing the target's creation identity. Multiple
/// legacy keys can share a token, but (source, source_id) is globally unique.
async fn rebound_provider_fields(
    keys: &EncryptionKeys,
    token: &UserProviderToken,
    target: &UserApiKey,
) -> AppResult<bson::Document> {
    use super::credential_record_service::{self as records, CredentialRecord};
    let mut versions = target.secret_context_versions.clone();
    let mut set = bson::Document::new();
    for (source, target_field, ciphertext) in [
        (
            "api_key_encrypted",
            "credential_encrypted",
            token.api_key_encrypted.as_deref(),
        ),
        (
            "access_token_encrypted",
            "access_token_encrypted",
            token.access_token_encrypted.as_deref(),
        ),
        (
            "refresh_token_encrypted",
            "refresh_token_encrypted",
            token.refresh_token_encrypted.as_deref(),
        ),
    ] {
        let rebound = records::rebind_optional(
            keys,
            &CredentialRecord::token(token),
            source,
            ciphertext,
            records::FieldDestination {
                collection: COLLECTION_NAME,
                record_id: &target.id,
                owner_id: &target.user_id,
                field: target_field,
            },
            &mut versions,
        )
        .await?;
        set.insert(target_field, optional_binary_bson(rebound.as_ref()));
    }
    set.insert(
        records::VERSIONS,
        bson::to_bson(&versions)
            .map_err(|_| AppError::Internal("Invalid credential version map".into()))?,
    );
    Ok(set)
}

/// Apply an explicitly authorized API-key replacement in the transaction that
/// stores its provider token. The supplied snapshot avoids syncing a later login.
pub(crate) async fn replace_provider_api_key_in_transaction(
    db: &Database,
    encryption_keys: &EncryptionKeys,
    session: &mut crate::services::service_history::transaction::Transaction,
    token: &UserProviderToken,
) -> AppResult<()> {
    let mut cursor=crate::services::service_history::collection::<UserApiKey>(db,COLLECTION_NAME).find(doc! {
        "user_id":&token.user_id,"provider_config_id":&token.provider_config_id,"connection_id":null,
        "status":{"$nin":["revoked","failed"]},"credential_type":{"$ne":"node_managed"}
    }).session(&mut *session).await?;
    while cursor.advance(&mut *session).await? {
        let key = cursor.deserialize_current()?;
        let mut set = rebound_provider_fields(encryption_keys, token, &key).await?;
        set.extend(doc! {"credential_type":"api_key","token_scopes":bson::Bson::Null,"expires_at":bson::Bson::Null,
            "status":"active","error_message":bson::Bson::Null,"updated_at":bson::DateTime::from_chrono(token.updated_at),
            "last_authorized_at":bson::DateTime::from_chrono(token.updated_at)});
        let mut literal = bson::Document::new();
        for (field, value) in set {
            literal.insert(field, doc! {"$literal":value});
        }
        literal.insert("credential_epoch", credential_epoch_add_expr());
        crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
            .update_one(
                doc! {"_id":&key.id,"user_id":&key.user_id},
                vec![doc! {"$set":literal}],
            )
            .session(&mut *session)
            .await?;
    }
    Ok(())
}

async fn sync_provider_token_to_api_keys_impl(
    db: &Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    provider_config_id: &str,
    last_authorized_at: Option<bson::DateTime>,
    routine_refresh: bool,
) -> AppResult<()> {
    // Stream the inventory; each destination and its authenticated source are
    // reread in one snapshot/majority transaction before committing a copy.
    let mut cursor = db
        .collection::<bson::Document>(COLLECTION_NAME)
        .find(doc! {
            "user_id":&user_id,"provider_config_id":&provider_config_id,"connection_id":null,
            "status":{"$nin":["revoked","failed"]},"credential_type":{"$ne":"node_managed"}
        })
        .projection(doc! {"_id":1})
        .sort(doc! {"_id":1})
        .batch_size(64)
        .await?;
    while let Some(selected) = cursor.try_next().await? {
        let id = selected
            .get_str("_id")
            .map_err(|_| AppError::Internal("Invalid credential identity".into()))?
            .to_owned();
        let transaction_db = db.clone();
        let db = db.clone();
        let user_id = user_id.to_owned();
        let provider_config_id = provider_config_id.to_owned();
        super::service_history::transaction::run_send(&transaction_db, encryption_keys, move |session, encryption_keys| {
            let db = db.clone();
            let id = id.clone();
            let user_id = user_id.clone();
            let provider_config_id = provider_config_id.clone();
            Box::pin(async move {
            let result:AppResult<()>=async {
                let Some(raw)=db.collection::<bson::Document>(COLLECTION_NAME).find_one(doc! {
                    "_id":&id,"user_id":&user_id,"provider_config_id":&provider_config_id,"connection_id":null,
                    "status":{"$nin":["revoked","failed"]},"credential_type":{"$ne":"node_managed"}
                }).session(&mut *session).await? else {return Ok(());};
                let key:UserApiKey=bson::from_document(raw.clone()).map_err(|_|AppError::Internal("Invalid credential storage".into()))?;
                let token=db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS).find_one(doc! {
                    "user_id":&user_id,"provider_config_id":&provider_config_id,"status":{"$in":["active","expired","refresh_failed"]}
                }).session(&mut *session).await?;
                let now=bson::DateTime::from_chrono(Utc::now());
                let mut set=if let Some(token)=&token {
                    let mut set=rebound_provider_fields(encryption_keys,token,&key).await?;
                    set.extend(doc! {"credential_type":provider_token_type_to_api_key_type(&token.token_type)?,
                        "token_scopes":optional_string_bson(token.token_scopes.as_deref()),"expires_at":optional_datetime_bson(token.expires_at),
                        "status":&token.status,"last_used_at":optional_datetime_bson(token.last_used_at),
                        "error_message":optional_string_bson(token.error_message.as_deref()),"updated_at":now,
                        "oauth_app_observation":if token.token_type=="oauth2" {doc! {
                            "source":OAuthAppSource::from_credential_owner(token.credential_user_id.as_deref()).as_str(),
                            "credential_epoch":key.credential_epoch,"observed_at":now}.into()} else {bson::Bson::Null}});
                    set
                } else {
                    let mut versions=key.secret_context_versions.clone();
                    for field in ["credential_encrypted","access_token_encrypted","refresh_token_encrypted"] {versions.remove(field);}
                    doc! {"credential_encrypted":bson::Bson::Null,"access_token_encrypted":bson::Bson::Null,"refresh_token_encrypted":bson::Bson::Null,
                        "secret_context_versions":bson::to_bson(&versions).map_err(|_|AppError::Internal("Invalid credential version map".into()))?,
                        "token_scopes":bson::Bson::Null,"expires_at":bson::Bson::Null,"status":"revoked","error_message":bson::Bson::Null,"updated_at":now}
                };
                let filter=super::credential_record_service::exact_source_filter(COLLECTION_NAME,&raw)?;
                let write=if let Some(stamp)=last_authorized_at {
                    set.insert("last_authorized_at",stamp);
                    let mut literal=bson::Document::new();for (field,value) in set {literal.insert(field,doc! {"$literal":value});}
                    literal.insert("credential_epoch",credential_epoch_add_expr());
                    literal.insert("oauth_app_observation",oauth_app_observation_expr(token.as_ref().filter(|t|t.token_type=="oauth2")
                        .map(|t|OAuthAppSource::from_credential_owner(t.credential_user_id.as_deref())),now));
                    super::service_history::collection::<UserApiKey>(&db,COLLECTION_NAME).update_one(filter,vec![doc! {"$set":literal}])
                } else { super::service_history::collection::<UserApiKey>(&db,COLLECTION_NAME).update_one(filter,doc! {"$set":set}) };
                let write=if routine_refresh {write.routine_refresh()}else{write};
                if write.session(&mut *session).await?.matched_count!=1 {return Err(AppError::Conflict("Credential changed during provider synchronization".into()));}
                Ok(())
            }.await;
            super::api_key_mutation_service::transaction_result(result)
            })
        }).await.map_err(super::api_key_mutation_service::map_transaction_error)?;
    }
    Ok(())
}

/// Multi-connection OAuth callback write path.
///
/// Writes a freshly-minted OAuth/device-code token directly onto the
/// `UserApiKey` row identified by `connection_id`, encrypting tokens
/// before storage and flipping the row from `pending_auth` to `active`.
/// Unlike [`sync_provider_token_to_api_keys`] (which fans out per
/// `(user, provider)`), this function is scoped to a single key — one
/// connection's authorization can never clobber a sibling connection's
/// token, even when both belong to the same `(user, provider)` pair.
///
/// Callers (`handle_oauth_callback`, `store_device_code_tokens`) reach
/// this path only when `OAuthState.connection_id` is `Some`. The
/// `connection_id` is unique across `user_api_keys` (enforced by the
/// partial unique index added in `db.rs::ensure_indexes`).
///
/// Errors:
/// - `AppError::NotFound` if no `UserApiKey` matches the connection_id
///   (e.g. the user deleted the pending placeholder mid-flow).
/// - Encryption / database errors bubble up unchanged.
#[allow(clippy::too_many_arguments)]
pub async fn write_oauth_tokens_to_key(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    connection_id: &str,
    access_token: &str,
    refresh_token: Option<&str>,
    token_scopes: Option<&str>,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
    app_source: Option<OAuthAppSource>,
) -> AppResult<()> {
    write_oauth_tokens_to_key_with_issuing_app(
        db,
        encryption_keys,
        connection_id,
        access_token,
        refresh_token,
        token_scopes,
        expires_at,
        app_source,
        None,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn write_oauth_tokens_to_key_with_issuing_app(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    connection_id: &str,
    access_token: &str,
    refresh_token: Option<&str>,
    token_scopes: Option<&str>,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
    app_source: Option<OAuthAppSource>,
    issuing_app: Option<&crate::models::user_api_key::OAuthIssuingApp>,
    reconnect_state: Option<&str>,
) -> AppResult<()> {
    use super::credential_record_service as records;
    let selector = doc! {"connection_id":connection_id,"status":{"$nin":["revoked","failed"]}};
    let Some(raw) = db
        .collection::<bson::Document>(COLLECTION_NAME)
        .find_one(selector)
        .await?
    else {
        return Err(AppError::NotFound(
            "OAuth connection is no longer writable".into(),
        ));
    };
    let key: UserApiKey = bson::from_document(raw.clone())
        .map_err(|_| AppError::Internal("Invalid credential storage".into()))?;
    let predicate = records::exact_source_filter(COLLECTION_NAME, &raw)?;
    let mut versions = key.secret_context_versions.clone();
    let access_enc = records::encrypt(
        encryption_keys,
        COLLECTION_NAME,
        &key.id,
        &key.user_id,
        "access_token_encrypted",
        access_token.as_bytes(),
    )
    .await?;
    records::mark_version(&mut versions, encryption_keys, "access_token_encrypted");
    let refresh_enc = match refresh_token.filter(|value| !value.is_empty()) {
        Some(rt) => {
            let encrypted = records::encrypt(
                encryption_keys,
                COLLECTION_NAME,
                &key.id,
                &key.user_id,
                "refresh_token_encrypted",
                rt.as_bytes(),
            )
            .await?;
            records::mark_version(&mut versions, encryption_keys, "refresh_token_encrypted");
            Some(encrypted)
        }
        None => None,
    };
    versions.remove("credential_encrypted");
    let now = bson::DateTime::from_chrono(Utc::now());

    let mut set_doc = doc! {
        "credential_type": "oauth2",
        "secret_context_versions":{"$literal":bson::to_bson(&versions).map_err(|_|AppError::Internal("Invalid credential version map".into()))?},
        "access_token_encrypted": optional_binary_bson(Some(&access_enc)),
        "expires_at": optional_datetime_bson(expires_at),
        "status": "active",
        "error_message": bson::Bson::Null,
        // Fresh-authorization marker (NyxID#917): set here (the only fresh-auth
        // callback write path), NOT on token refresh, so the manage-scopes
        // re-auth flow can complete when it advances — robust even when the
        // granted scopes don't change.
        "last_authorized_at": &now,
        "updated_at": &now,
    };
    // Preserve existing `refresh_token_encrypted` / `token_scopes` when the
    // provider omits them on this exchange. Many providers only return
    // `refresh_token` on the initial grant, and `scope` is optional in token
    // responses (NyxID#917 follow-up): writing Null on every callback would
    // silently destroy refresh capability or the recorded grant while
    // `last_authorized_at` still advances, so the wizard would report success
    // on a connection that's about to fail or has lost its scope set.
    if let Some(refresh) = refresh_enc.as_ref() {
        set_doc.insert(
            "refresh_token_encrypted",
            optional_binary_bson(Some(refresh)),
        );
    }
    if let Some(scopes) = token_scopes {
        set_doc.insert("token_scopes", doc! {"$literal":scopes});
    }
    // Preserve the existing `credential_encrypted` (which is None for
    // OAuth keys); explicit unset so a previously-set credential cannot
    // mask the new access_token at proxy time.
    set_doc.insert("credential_encrypted", bson::Bson::Null);
    set_doc.insert("credential_epoch", credential_epoch_add_expr());
    set_doc.insert(
        "oauth_app_observation",
        oauth_app_observation_expr(app_source, now),
    );
    if let Some(app) = issuing_app {
        if refresh_enc.is_none() {
            set_doc.insert("refresh_token_encrypted", bson::Bson::Null);
            versions.remove("refresh_token_encrypted");
            set_doc.insert("secret_context_versions",doc!{"$literal":bson::to_bson(&versions).map_err(|_|AppError::Internal("Invalid version map".into()))?});
        }
        if token_scopes.is_none() {
            set_doc.insert("token_scopes", bson::Bson::Null);
        }
        let observation = set_doc
            .get_document_mut("oauth_app_observation")
            .map_err(|_| AppError::Internal("Missing OAuth app observation".into()))?;
        observation.insert("issuing_app", doc!{"$literal":bson::to_bson(app).map_err(|_| AppError::Internal("Invalid issuing application".into()))?});
    }

    // Exclude terminal-status rows from the write. `revoked` / `failed`
    // are terminal by design (matching `sync_provider_token_to_api_keys`
    // and `fail_pending_placeholders_for_provider`): once a user has
    // revoked the key or it failed, a duplicate or late provider
    // callback must not resurrect it back to `active`. A fresh add
    // (`pending_auth`) and a re-authorization of a live connection
    // (`active` / `expired`) are both still matched.
    let result = super::personal_erasure_service::issuance::key_mutation(
        doc! {"connection_id":connection_id},
        &set_doc.clone(),
        access_token,
        refresh_token,
        async {
            let update = vec![
                doc! { "$set": set_doc },
                doc! { "$unset": ["oauth_attempt_nonce"] },
            ];
            match reconnect_state {
                Some(state) => {
                    update_oauth_key(db, predicate, update, OAuthCompletion::Reconnect(state)).await
                }
                None => {
                    super::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
                        .update_one(predicate, update)
                        .await
                }
            }
        },
    )
    .await?
    .map_err(super::api_key_mutation_service::map_transaction_error)?;

    if result.matched_count == 0 {
        return Err(AppError::NotFound(format!(
            "No writable UserApiKey found for connection_id {connection_id} \
             (it may not exist, or may have been revoked / already failed)"
        )));
    }

    tracing::info!(
        connection_id = %connection_id,
        "OAuth tokens written to UserApiKey (multi-connection path)"
    );

    Ok(())
}

/// Chat-only token write. The attempt nonce is part of the mutation filter,
/// so a callback from an older popup cannot activate a retried connection.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub async fn write_chat_oauth_tokens_to_key(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    connection_id: &str,
    attempt_nonce: &str,
    access_token: &str,
    refresh_token: Option<&str>,
    token_scopes: Option<&str>,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
    app_source: Option<OAuthAppSource>,
) -> AppResult<bool> {
    write_chat_oauth_tokens_to_key_with_issuing_app(
        db,
        encryption_keys,
        connection_id,
        attempt_nonce,
        access_token,
        refresh_token,
        token_scopes,
        expires_at,
        app_source,
        None,
        None,
    )
    .await
}

pub(crate) struct ImageWrite<'a> {
    pub key: UserApiKey,
    pub predicate: bson::Document,
    pub service_id: &'a str,
    pub started_at: chrono::DateTime<Utc>,
    pub app: &'a super::user_credentials_service::ResolvedOAuthCredentials,
}

pub(crate) async fn clear_image_attempt(
    db: &Database,
    owner: &str,
    key_id: &str,
    attempt: &str,
) -> AppResult<u64> {
    Ok(
        super::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
            .update_one(
                doc! {"_id":key_id,"user_id":owner,"oauth_attempt_nonce":attempt},
                doc! {"$unset":{"oauth_attempt_nonce":""}},
            )
            .await?
            .modified_count,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn write_chat_oauth_tokens_to_key_with_issuing_app(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    connection_id: &str,
    attempt_nonce: &str,
    access_token: &str,
    refresh_token: Option<&str>,
    token_scopes: Option<&str>,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
    app_source: Option<OAuthAppSource>,
    issuing_app: Option<&crate::models::user_api_key::OAuthIssuingApp>,
    image: Option<ImageWrite<'_>>,
) -> AppResult<bool> {
    use super::credential_record_service as records;
    let (key, predicate, image) = if let Some(image) = image {
        (
            image.key,
            image.predicate,
            Some((image.service_id, image.app, image.started_at)),
        )
    } else {
        let mut selector =
            doc! {"connection_id":connection_id,"status":{"$nin":["revoked","failed"]}};
        selector.insert("oauth_attempt_nonce", attempt_nonce);
        let Some(raw) = db
            .collection::<bson::Document>(COLLECTION_NAME)
            .find_one(selector)
            .await?
        else {
            return Ok(false);
        };
        let key: UserApiKey = bson::from_document(raw.clone())
            .map_err(|_| AppError::Internal("Invalid credential storage".into()))?;
        let predicate = records::exact_source_filter(COLLECTION_NAME, &raw)?;
        (key, predicate, None)
    };
    let mut versions = key.secret_context_versions.clone();
    let access_enc = records::encrypt(
        encryption_keys,
        COLLECTION_NAME,
        &key.id,
        &key.user_id,
        "access_token_encrypted",
        access_token.as_bytes(),
    )
    .await?;
    records::mark_version(&mut versions, encryption_keys, "access_token_encrypted");
    let refresh_enc = match refresh_token.filter(|value| !value.is_empty()) {
        Some(rt) => {
            let encrypted = records::encrypt(
                encryption_keys,
                COLLECTION_NAME,
                &key.id,
                &key.user_id,
                "refresh_token_encrypted",
                rt.as_bytes(),
            )
            .await?;
            records::mark_version(&mut versions, encryption_keys, "refresh_token_encrypted");
            Some(encrypted)
        }
        None => None,
    };
    versions.remove("credential_encrypted");
    let now = bson::DateTime::from_chrono(Utc::now());
    let mut set_doc = doc! {
        "credential_type": "oauth2",
        "secret_context_versions":{"$literal":bson::to_bson(&versions).map_err(|_|AppError::Internal("Invalid credential version map".into()))?},
        "access_token_encrypted": optional_binary_bson(Some(&access_enc)),
        "expires_at": optional_datetime_bson(expires_at),
        "status": "active",
        "error_message": bson::Bson::Null,
        "last_authorized_at": &now,
        "updated_at": &now,
    };
    if let Some(refresh) = refresh_enc.as_ref() {
        set_doc.insert(
            "refresh_token_encrypted",
            optional_binary_bson(Some(refresh)),
        );
    }
    if let Some(scopes) = token_scopes {
        set_doc.insert("token_scopes", doc! {"$literal":scopes});
    }
    set_doc.insert("credential_encrypted", bson::Bson::Null);
    set_doc.insert("credential_epoch", credential_epoch_add_expr());
    set_doc.insert(
        "oauth_app_observation",
        oauth_app_observation_expr(app_source, now),
    );
    if let Some(app) = issuing_app {
        if refresh_enc.is_none() {
            set_doc.insert("refresh_token_encrypted", bson::Bson::Null);
            versions.remove("refresh_token_encrypted");
            set_doc.insert("secret_context_versions",doc!{"$literal":bson::to_bson(&versions).map_err(|_|AppError::Internal("Invalid version map".into()))?});
        }
        if token_scopes.is_none() {
            set_doc.insert("token_scopes", bson::Bson::Null);
        }
        let observation = set_doc
            .get_document_mut("oauth_app_observation")
            .map_err(|_| AppError::Internal("Missing OAuth app observation".into()))?;
        observation.insert("issuing_app", doc!{"$literal":bson::to_bson(app).map_err(|_| AppError::Internal("Invalid issuing application".into()))?});
    }

    let completion = if let Some((service, app, started_at)) = image {
        set_doc.insert("connection_id", doc! {"$literal":connection_id});
        set_doc.insert("credential_source", app.app_source.as_str());
        if key.user_oauth_client_id_encrypted.is_none() && app.app_source == OAuthAppSource::Byo {
            set_doc.extend(
                byo_client_fields(
                    encryption_keys,
                    &key,
                    &mut versions,
                    &app.client_id,
                    app.client_secret.as_deref().map(String::as_str),
                )
                .await?,
            );
        }
        Some(OAuthCompletion::Image {
            service: doc! {"_id": service, "user_id": &key.user_id, "api_key_id": &key.id,
            "is_active": true, "credential_binding":{"$ne":"platform"}, "deleted_at":null},
            states: doc! {
                "user_id": &key.user_id,
                "provider_config_id": &key.provider_config_id,
                "created_at": {"$lte": bson::DateTime::from_chrono(started_at)},
                "$or": [{"connection_id": connection_id}, {"image_consent.key_id": &key.id}],
            },
        })
    } else {
        None
    };
    let update = vec![
        doc! {"$set":set_doc.clone()},
        doc! {"$unset":["oauth_attempt_nonce"]},
    ];
    let result = super::personal_erasure_service::issuance::key_mutation(
        doc! {"connection_id":connection_id},
        &set_doc,
        access_token,
        refresh_token,
        async {
            match completion {
                Some(completion) => update_oauth_key(db, predicate, update, completion).await,
                None => {
                    super::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
                        .update_one(predicate, update)
                        .await
                }
            }
        },
    )
    .await??;

    Ok(result.matched_count == 1)
}

/// Mark placeholder UserApiKey rows tied to a denied or failed OAuth
/// flow so the wizard's polling can exit immediately instead of waiting for
/// the 5-minute deadline.
///
/// The status filter keeps this race-safe: an OAuth callback that already
/// activated a credential is no longer `pending_auth`, so it will not be
/// overwritten by a late provider error callback.
///
/// Legacy-only fan-out: scoped to `connection_id: null` so a denial on
/// one legacy flow cannot mark a concurrent multi-connection placeholder
/// (different `connection_id`) as failed. Multi-connection failures are
/// recorded directly on their own `UserApiKey` row by
/// [`crate::services::user_token_service::refresh_user_api_key_in_place`]
/// or the OAuth callback's multi-connection branch.
pub async fn fail_pending_placeholders_for_provider(
    db: &mongodb::Database,
    user_id: &str,
    provider_config_id: &str,
    error_message: &str,
) -> AppResult<u64> {
    let message = normalize_error_message(error_message);
    let result = crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
        .update_many(
            doc! {
                "user_id": user_id,
                "provider_config_id": provider_config_id,
                "status": { "$in": ["pending_auth"] },
                "credential_type": { "$ne": "node_managed" },
                "connection_id": null,
            },
            doc! {
                "$set": {
                    "status": "failed",
                    "error_message": message,
                    "credential_encrypted": bson::Bson::Null,
                    "access_token_encrypted": bson::Bson::Null,
                    "refresh_token_encrypted": bson::Bson::Null,
                    "token_scopes": bson::Bson::Null,
                    "expires_at": bson::Bson::Null,
                    "updated_at": bson::DateTime::from_chrono(Utc::now()),
                },
                "$unset": { "oauth_attempt_nonce": "" },
            },
        )
        .await?;

    Ok(result.modified_count)
}

/// Mark a single multi-connection OAuth placeholder (identified by its
/// `connection_id`) as `failed` with an actionable message. Used by the
/// OAuth callback failure arms for wizard / BYO-Custom-App flows, where the
/// placeholder carries a non-null `connection_id` and is therefore skipped by
/// the legacy `connection_id: null` fan-out in
/// `fail_pending_placeholders_for_provider`.
///
/// Race-safe: only `pending_auth` rows are touched, so a callback that
/// already activated the credential, or a row the user revoked, is never
/// overwritten by a late provider-error callback.
pub async fn fail_connection_placeholder(
    db: &mongodb::Database,
    connection_id: &str,
    error_message: &str,
) -> AppResult<u64> {
    let message = normalize_error_message(error_message);
    let result = crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
        .update_one(
            doc! {
                "connection_id": connection_id,
                "status": { "$in": ["pending_auth"] },
                "credential_type": { "$ne": "node_managed" },
            },
            doc! {
                "$set": {
                    "status": "failed",
                    "error_message": message,
                    "credential_encrypted": bson::Bson::Null,
                    "access_token_encrypted": bson::Bson::Null,
                    "refresh_token_encrypted": bson::Bson::Null,
                    "token_scopes": bson::Bson::Null,
                    "expires_at": bson::Bson::Null,
                    "updated_at": bson::DateTime::from_chrono(Utc::now()),
                },
                "$unset": { "oauth_attempt_nonce": "" },
            },
        )
        .await?;

    Ok(result.modified_count)
}

/// Chat-only failure write guarded by the active OAuth generation.
///
/// An active credential remains usable when the user denies or abandons a
/// reauthorization. The attempt nonce is still removed so a late callback
/// from that denied generation cannot replace it. Pending placeholders keep
/// the existing terminal-failure behavior.
pub async fn fail_chat_oauth_placeholder(
    db: &mongodb::Database,
    connection_id: &str,
    attempt_nonce: &str,
    error_message: &str,
) -> AppResult<u64> {
    let message = normalize_error_message(error_message);
    let result = crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
        .update_one(
            doc! {
                "connection_id": connection_id,
                "oauth_attempt_nonce": attempt_nonce,
                "credential_type": { "$ne": "node_managed" },
            },
            vec![
                doc! {
                    "$set": {
                        "status": {
                            "$cond": [
                                { "$eq": ["$status", "pending_auth"] },
                                "failed",
                                "$status",
                            ]
                        },
                        "error_message": {
                            "$cond": [
                                { "$eq": ["$status", "pending_auth"] },
                                &message,
                                "$error_message",
                            ]
                        },
                        "credential_encrypted": {
                            "$cond": [
                                { "$eq": ["$status", "pending_auth"] },
                                bson::Bson::Null,
                                "$credential_encrypted",
                            ]
                        },
                        "access_token_encrypted": {
                            "$cond": [
                                { "$eq": ["$status", "pending_auth"] },
                                bson::Bson::Null,
                                "$access_token_encrypted",
                            ]
                        },
                        "refresh_token_encrypted": {
                            "$cond": [
                                { "$eq": ["$status", "pending_auth"] },
                                bson::Bson::Null,
                                "$refresh_token_encrypted",
                            ]
                        },
                        "token_scopes": {
                            "$cond": [
                                { "$eq": ["$status", "pending_auth"] },
                                bson::Bson::Null,
                                "$token_scopes",
                            ]
                        },
                        "expires_at": {
                            "$cond": [
                                { "$eq": ["$status", "pending_auth"] },
                                bson::Bson::Null,
                                "$expires_at",
                            ]
                        },
                        "updated_at": {
                            "$cond": [
                                { "$eq": ["$status", "pending_auth"] },
                                bson::DateTime::from_chrono(Utc::now()),
                                "$updated_at",
                            ]
                        },
                    }
                },
                doc! { "$unset": "oauth_attempt_nonce" },
            ],
        )
        .await?;

    Ok(result.modified_count)
}

/// Start or retry a chat OAuth attempt on one connection.
///
/// Every matching key receives the attempt nonce. Only already-unhealthy
/// states receive the same reset used by the legacy reconnect path. In
/// particular, initiating a reauthorization for an active key preserves its
/// working credential until a guarded token exchange succeeds.
pub async fn begin_chat_oauth_attempt(
    db: &mongodb::Database,
    user_id: &str,
    connection_id: &str,
    attempt_nonce: &str,
) -> AppResult<()> {
    let reset_statuses = vec!["failed", "refresh_failed", "expired", "pending_auth"];
    let should_reset = || doc! { "$in": ["$status", &reset_statuses] };
    let now = bson::DateTime::from_chrono(Utc::now());
    let result = crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
        .update_one(
            doc! {
                "user_id": user_id,
                "connection_id": connection_id,
                "credential_type": { "$ne": "node_managed" },
            },
            vec![doc! {
                "$set": {
                    "credential_type": {
                        "$cond": [should_reset(), "oauth2", "$credential_type"]
                    },
                    "credential_encrypted": {
                        "$cond": [should_reset(), bson::Bson::Null, "$credential_encrypted"]
                    },
                    "access_token_encrypted": {
                        "$cond": [should_reset(), bson::Bson::Null, "$access_token_encrypted"]
                    },
                    "refresh_token_encrypted": {
                        "$cond": [should_reset(), bson::Bson::Null, "$refresh_token_encrypted"]
                    },
                    "token_scopes": {
                        "$cond": [should_reset(), bson::Bson::Null, "$token_scopes"]
                    },
                    "expires_at": {
                        "$cond": [should_reset(), bson::Bson::Null, "$expires_at"]
                    },
                    "status": {
                        "$cond": [should_reset(), "pending_auth", "$status"]
                    },
                    "error_message": {
                        "$cond": [should_reset(), bson::Bson::Null, "$error_message"]
                    },
                    "oauth_attempt_nonce": attempt_nonce,
                    "updated_at": {
                        "$cond": [should_reset(), &now, "$updated_at"]
                    },
                }
            }],
        )
        .await?;

    if result.matched_count == 0 {
        return Err(AppError::NotFound(
            "OAuth connection key not found".to_string(),
        ));
    }
    Ok(())
}

/// Fail the OAuth placeholder(s) for a denied/failed callback, routing to the
/// right strategy: multi-connection flows (non-null `connection_id`) fail
/// their specific row; legacy flows fan out across `connection_id: null`
/// placeholders for the provider.
pub async fn fail_oauth_placeholders(
    db: &mongodb::Database,
    owner_id: &str,
    provider_config_id: &str,
    connection_id: Option<&str>,
    error_message: &str,
) -> AppResult<u64> {
    match connection_id {
        Some(conn_id) => fail_connection_placeholder(db, conn_id, error_message).await,
        None => {
            fail_pending_placeholders_for_provider(db, owner_id, provider_config_id, error_message)
                .await
        }
    }
}

/// Expire abandoned channel attempts without touching completed OAuth connections.
pub async fn expire_pending_channel_connections(db: &mongodb::Database) -> AppResult<u64> {
    let result = crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
        .delete_many(doc! {
            "source": "channel_onboarding",
            "credential_type": "oauth2",
            "status": "pending_auth",
            "created_at": { "$lt": bson::DateTime::from_chrono(Utc::now() - chrono::Duration::hours(1)) },
        })
        .await?;
    Ok(result.deleted_count)
}

/// Lazy reconciliation of a single `pending_auth` OAuth placeholder. Called
/// from the wizard's polling endpoint (`GET /api/v1/keys/{id}`) so each poll
/// is a chance to converge the placeholder to a terminal status without
/// waiting on the OAuth callback to push the update.
///
/// Two passes:
///
/// 1. **Sync from a fresh token** (issue #653 success path). If a
///    `UserProviderToken` exists for this `(user_id, provider_config_id)`
///    AND it is fresher than this placeholder's `updated_at` (the OAuth
///    callback inserted/updated a token after the placeholder was created),
///    re-run `sync_provider_token_to_api_keys` so the placeholder is
///    promoted to `active`. This catches the race / silent-sync-failure
///    case while leaving previously-stored tokens alone.
///
///    The freshness check is critical: a `UserProviderToken` from a *prior*
///    successful OAuth (still in the DB because the user previously
///    connected this provider) must NOT be applied to a fresh `pending_
///    auth` placeholder created for a *new* OAuth attempt. Doing so would
///    flip the wizard to "Done" the moment it starts polling, before the
///    user has even completed the in-flight consent on the provider page.
///
/// 2. **Fail abandoned flows** (issue #653 cancel/deny path). If the row
///    is still `pending_auth` AND no live (non-expired) `OAuthState` row
///    remains for this `(user_id, provider_config_id)`, the OAuth flow has
///    been abandoned: the user cancelled on the provider page, the network
///    dropped before the callback landed, or the state TTL expired. Mark
///    the placeholder `failed` so the wizard's next poll exits with a
///    clear message instead of hanging until its 5-minute deadline.
///
/// Best-effort: any error here is bubbled but the caller (the read
/// handler) should log + ignore so the read still proceeds with whatever
/// state currently exists. No-op for non-pending rows, non-OAuth keys, or
/// keys without a `provider_config_id`.
pub async fn reconcile_pending_oauth_placeholder(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    api_key_id: &str,
) -> AppResult<()> {
    crate::services::service_history::context::scope(
        crate::services::service_history::context::system("oauth_placeholder_reconciliation"),
        reconcile_pending_oauth_placeholder_impl(db, encryption_keys, user_id, api_key_id),
    )
    .await
}

async fn reconcile_pending_oauth_placeholder_impl(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    api_key_id: &str,
) -> AppResult<()> {
    let api_key = match get_api_key(db, user_id, api_key_id).await {
        Ok(k) => k,
        // Caller (the read handler) will surface 404 next; nothing to
        // reconcile.
        Err(_) => return Ok(()),
    };
    if api_key.status != "pending_auth" {
        return Ok(());
    }
    let Some(provider_config_id) = api_key.provider_config_id.as_deref() else {
        return Ok(());
    };

    // Pass 1: pull forward only if a token landed AFTER this placeholder
    // was last touched. A token from a previous OAuth must not retroactively
    // mark a fresh placeholder active.
    //
    // LEGACY-ONLY. Multi-connection keys are activated directly by their
    // own OAuth callback (`write_oauth_tokens_to_key`) and never read from
    // `user_provider_tokens`. Running Pass 1 for them would be the "B1"
    // silent-failure mode: a legacy *sibling* token's refresh bumps
    // `user_provider_tokens.updated_at` past this pending key's
    // `updated_at`, Pass 1 inherits that unrelated token, and the
    // multi-connection placeholder flips to `active` with the wrong
    // credentials before the user even authorizes on the provider page.
    // Pass 2 below still runs for multi-connection keys (scoped by
    // `connection_id`) so abandoned flows are still swept to `failed`.
    if api_key.connection_id.is_none() {
        let candidate_token = db
            .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .find_one(doc! {
                "user_id": user_id,
                "provider_config_id": provider_config_id,
                "status": { "$in": ["active", "expired", "refresh_failed"] },
            })
            .await?;
        if let Some(token) = candidate_token
            && token.updated_at > api_key.updated_at
        {
            sync_provider_token_to_api_keys(db, encryption_keys, user_id, provider_config_id)
                .await?;
            // Re-read; if pass 1 promoted us to `active`, we're done.
            let api_key = match get_api_key(db, user_id, api_key_id).await {
                Ok(k) => k,
                Err(_) => return Ok(()),
            };
            if api_key.status != "pending_auth" {
                return Ok(());
            }
        }
    }

    // Pass 2: mark failed if the OAuth state is gone (abandoned flow).
    // Runs for BOTH legacy and multi-connection placeholders.
    //
    // The `$or` on `user_id` / `target_user_id` is critical for org-scoped
    // wizard flows. When an admin runs `nyxid service add --org X`, the
    // placeholder lives under the org user_id, but `OAuthState.user_id` is
    // the *actor* (admin) and the org user_id lives in
    // `OAuthState.target_user_id`. Querying only by `user_id` would never
    // find the live state for org flows, so Pass 2 would fire on the very
    // first poll and fail every legitimate org-scoped placeholder.
    //
    // For multi-connection placeholders the live-state lookup is further
    // narrowed by `connection_id`: each connection's OAuth flow has its
    // own `OAuthState` row carrying that id (threaded through
    // `initiate_oauth_connect` / `request_device_code`). Without this
    // narrowing, a *sibling* connection's in-flight `OAuthState` for the
    // same `(user, provider)` would keep this placeholder pending forever
    // — abandonment would never be detected.
    //
    // ORDERING REQUIREMENT (see design doc §4.2/§4.3): the multi-connection
    // `create_key` path MUST insert the `OAuthState` (carrying the
    // connection_id) before — or in the same logical unit as — minting
    // the `pending_auth` placeholder. Otherwise a `GET /keys/:id` poll in
    // the gap between placeholder-mint and state-insert would find no
    // matching state and fail the placeholder prematurely.
    let now = bson::DateTime::from_chrono(Utc::now());
    let mut state_filter = doc! {
        "$or": [
            { "user_id": user_id },
            { "target_user_id": user_id },
        ],
        "provider_config_id": provider_config_id,
        "expires_at": { "$gt": &now },
    };
    if let Some(ref conn_id) = api_key.connection_id {
        state_filter.insert("connection_id", conn_id.as_str());
    }
    let live_state_count = db
        .collection::<OAuthState>(OAUTH_STATES)
        .count_documents(state_filter)
        .await?;
    if live_state_count > 0 {
        return Ok(());
    }

    // Grace window for fresh multi-connection placeholders.
    //
    // `create_key` mints a multi-connection placeholder (`connection_id:
    // Some(..)`), and the wizard's *subsequent, separate* OAuth-initiate
    // request creates the connection-scoped `OAuthState` a beat later.
    // Between those two requests a `GET /keys/:id` poll would find no
    // matching state and — because Pass 2 is connection-scoped — fail
    // the placeholder prematurely. Don't fail a multi-connection
    // placeholder younger than this window; its `OAuthState` is expected
    // imminently. Legacy placeholders are exempt: their Pass 2 lookup is
    // by `(user, provider)`, so a sibling's leftover state already
    // bridges the gap (and this path is unchanged from pre-multi-
    // connection behavior).
    let fresh_grace = chrono::Duration::seconds(60);
    if api_key.connection_id.is_some()
        && Utc::now().signed_duration_since(api_key.created_at) < fresh_grace
    {
        return Ok(());
    }

    let message = normalize_error_message(
        "Authorization timed out or was cancelled. Cancel and re-run the wizard to try again.",
    );
    crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
        .update_one(
            doc! {
                "_id": api_key_id,
                "user_id": user_id,
                "status": "pending_auth",
            },
            doc! {
                "$set": {
                    "status": "failed",
                    "error_message": message,
                    "credential_encrypted": bson::Bson::Null,
                    "access_token_encrypted": bson::Bson::Null,
                    "refresh_token_encrypted": bson::Bson::Null,
                    "token_scopes": bson::Bson::Null,
                    "expires_at": bson::Bson::Null,
                    "updated_at": &now,
                },
            },
        )
        .await?;

    Ok(())
}

pub async fn activate_node_managed_api_key(
    db: &mongodb::Database,
    user_id: &str,
    key_id: &str,
) -> AppResult<()> {
    reset_provider_api_key_state(db, user_id, key_id, "node_managed", "active").await
}

pub async fn mark_provider_connection_pending(
    db: &mongodb::Database,
    user_id: &str,
    key_id: &str,
    credential_type: &str,
) -> AppResult<()> {
    reset_provider_api_key_state(db, user_id, key_id, credential_type, "pending_auth").await
}

/// Reset a retryable provider connection after its replacement authorization
/// state has been persisted. The status filter prevents a fast callback that
/// already activated the key from being overwritten by the initiating request.
pub async fn mark_provider_connection_pending_by_connection_id(
    db: &mongodb::Database,
    user_id: &str,
    connection_id: &str,
    credential_type: &str,
) -> AppResult<()> {
    let result = crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
        .update_one(
            doc! {
                "user_id": user_id,
                "connection_id": connection_id,
                "status": { "$in": ["failed", "refresh_failed", "expired", "pending_auth"] },
            },
            doc! {
                "$set": {
                    "credential_type": credential_type,
                    "credential_encrypted": bson::Bson::Null,
                    "access_token_encrypted": bson::Bson::Null,
                    "refresh_token_encrypted": bson::Bson::Null,
                    "token_scopes": bson::Bson::Null,
                    "expires_at": bson::Bson::Null,
                    "status": "pending_auth",
                    "error_message": bson::Bson::Null,
                    "updated_at": bson::DateTime::from_chrono(Utc::now()),
                }
            },
        )
        .await?;

    if result.matched_count == 0 {
        let active =
            crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
                .count_documents(doc! {
                    "user_id": user_id,
                    "connection_id": connection_id,
                    "status": "active",
                })
                .await?
                > 0;
        if !active {
            return Err(AppError::NotFound(
                "Provider connection not found for this user".to_string(),
            ));
        }
    }

    Ok(())
}

/// Promote a `node_managed` `UserApiKey` to a direct credential type and
/// store a fresh encrypted credential. Used by PUT /keys when the caller
/// supplies a `credential` on a service whose backing key was previously
/// reconciled to `node_managed` (NyxID#418). `update_api_key` refuses to
/// touch node_managed records by design — this function is the explicit
/// opt-out for the server-held-credential flow.
///
/// Validates credential length and non-emptiness identically to
/// `update_api_key` so callers get consistent error messages.
pub async fn promote_node_managed_api_key(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    key_id: &str,
    credential_type: &str,
    credential: &str,
) -> AppResult<()> {
    if !VALID_CREDENTIAL_TYPES.contains(&credential_type) || credential_type == "node_managed" {
        return Err(AppError::ValidationError(format!(
            "Invalid target credential_type '{credential_type}' for promotion"
        )));
    }

    if credential.is_empty() {
        return Err(AppError::ValidationError(
            "Credential must not be empty".to_string(),
        ));
    }
    if credential.len() > MAX_CREDENTIAL_LENGTH {
        return Err(AppError::ValidationError(format!(
            "Credential exceeds maximum length of {MAX_CREDENTIAL_LENGTH} bytes"
        )));
    }

    // Reject provider-backed records: `sync_provider_token_to_api_keys`
    // refreshes every non-node_managed row that shares a provider_config_id
    // with the user's active `UserProviderToken`, so flipping the type
    // here would make the freshly stored credential eligible for
    // clobbering on the next provider callback/refresh. Callers who want
    // to rotate a provider-backed credential must go through the
    // provider's own OAuth / device-code / API-key flow. (Second Codex
    // review P2 of the NyxID#419 fix.)
    use super::credential_record_service as records;
    let raw = db
        .collection::<bson::Document>(COLLECTION_NAME)
        .find_one(doc! {"_id":key_id,"user_id":user_id})
        .await?
        .ok_or_else(|| AppError::NotFound("API key not found".into()))?;
    let existing: UserApiKey = bson::from_document(raw.clone())
        .map_err(|_| AppError::Internal("Invalid credential storage".into()))?;
    let predicate = records::exact_source_filter(COLLECTION_NAME, &raw)?;
    let mut versions = existing.secret_context_versions.clone();
    for field in [
        "credential_encrypted",
        "access_token_encrypted",
        "refresh_token_encrypted",
    ] {
        versions.remove(field);
    }
    if existing.credential_type != "node_managed" {
        return Err(AppError::NotFound(
            "Node-managed API key not found for this user".to_string(),
        ));
    }
    if existing.provider_config_id.is_some() {
        return Err(AppError::BadRequest(
            "Cannot store a server-held credential on a provider-backed service. \
             Use the provider's OAuth, device-code, or API-key flow to rotate \
             the credential, or register the endpoint as a custom service."
                .to_string(),
        ));
    }

    let encrypted = records::encrypt(
        encryption_keys,
        COLLECTION_NAME,
        &existing.id,
        &existing.user_id,
        "credential_encrypted",
        credential.as_bytes(),
    )
    .await?;
    records::mark_version(&mut versions, encryption_keys, "credential_encrypted");
    let encrypted_bson = bson::Binary {
        subtype: bson::spec::BinarySubtype::Generic,
        bytes: encrypted,
    };

    // `UserApiKey.provider_config_id` is serialized with
    // `skip_serializing_if = Option::is_none`, so normal (non-provider)
    // rows are stored with the field *absent*, not as `null`. Match
    // both states so promotion works for the common case where the
    // node_managed key was created without any provider link
    // (thirty-third-round Codex P1).
    let result = crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
        .update_one(
            predicate,
            vec![
                doc! {
                    "$set": {
                        "credential_type": credential_type,
                        "secret_context_versions":{"$literal":bson::to_bson(&versions).map_err(|_|AppError::Internal("Invalid credential version map".into()))?},
                        "credential_encrypted": encrypted_bson,
                        "access_token_encrypted": bson::Bson::Null,
                        "refresh_token_encrypted": bson::Bson::Null,
                        "token_scopes": bson::Bson::Null,
                        "expires_at": bson::Bson::Null,
                        "status": "active",
                        "error_message": bson::Bson::Null,
                        "updated_at": bson::DateTime::from_chrono(Utc::now()),
                        "credential_epoch": credential_epoch_add_expr(),
                    }
                },
                doc! { "$unset": ["oauth_attempt_nonce"] },
            ],
        )
        .await?;

    if result.matched_count == 0 {
        return Err(AppError::NotFound(
            "Node-managed API key not found for this user".to_string(),
        ));
    }

    Ok(())
}

async fn reset_provider_api_key_state(
    db: &mongodb::Database,
    user_id: &str,
    key_id: &str,
    credential_type: &str,
    status: &str,
) -> AppResult<()> {
    let result = crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
        .update_one(
            doc! { "_id": key_id, "user_id": user_id },
            doc! {
                "$set": {
                    "credential_type": credential_type,
                    "credential_encrypted": bson::Bson::Null,
                    "access_token_encrypted": bson::Bson::Null,
                    "refresh_token_encrypted": bson::Bson::Null,
                    "token_scopes": bson::Bson::Null,
                    "expires_at": bson::Bson::Null,
                    "status": status,
                    "error_message": bson::Bson::Null,
                    "updated_at": bson::DateTime::from_chrono(Utc::now()),
                },
                "$unset": { "oauth_attempt_nonce": "" },
            },
        )
        .await?;

    if result.matched_count == 0 {
        return Err(AppError::NotFound("API key not found".to_string()));
    }

    Ok(())
}

async fn encrypt_optional_secret(
    encryption_keys: &EncryptionKeys,
    id: &str,
    owner: &str,
    field: &str,
    secret: &str,
    versions: &mut std::collections::BTreeMap<String, u8>,
) -> AppResult<Option<Vec<u8>>> {
    if secret.is_empty() {
        Ok(None)
    } else {
        if secret.len() > MAX_CREDENTIAL_LENGTH {
            return Err(AppError::ValidationError(format!(
                "Credential exceeds maximum length of {MAX_CREDENTIAL_LENGTH} bytes"
            )));
        }
        let encrypted = super::credential_record_service::encrypt(
            encryption_keys,
            COLLECTION_NAME,
            id,
            owner,
            field,
            secret.as_bytes(),
        )
        .await?;
        super::credential_record_service::mark_version(versions, encryption_keys, field);
        Ok(Some(encrypted))
    }
}

fn provider_token_type_to_api_key_type(token_type: &str) -> AppResult<&'static str> {
    match token_type {
        "api_key" => Ok("api_key"),
        "oauth2" => Ok("oauth2"),
        other => Err(AppError::Internal(format!(
            "Unsupported provider token type '{other}'"
        ))),
    }
}

fn normalize_error_message(message: &str) -> String {
    let trimmed = message.trim();
    let message = if trimmed.is_empty() {
        "OAuth authorization failed"
    } else {
        trimmed
    };
    message.chars().take(MAX_ERROR_MESSAGE_LENGTH).collect()
}

fn optional_binary_bson(bytes: Option<&Vec<u8>>) -> bson::Bson {
    match bytes {
        Some(value) => bson::Bson::Binary(bson::Binary {
            subtype: bson::spec::BinarySubtype::Generic,
            bytes: value.clone(),
        }),
        None => bson::Bson::Null,
    }
}

/// Persist the BYO OAuth client that is about to authorize a
/// multi-connection add onto the connection's `UserApiKey` row
/// (docs/ONE_CLICK_OAUTH_CONNECTORS_SPEC.md D1/B3).
///
/// Refresh (`refresh_user_api_key_in_place`) and reconnect read client
/// credentials off the key first, so embedding at initiation pins them to
/// the client that actually issued the grant — editing the legacy
/// provider-level BYO row or provisioning a platform app later must not
/// silently switch the refresh client. The filter only matches a key
/// without embedded credentials: user-typed Custom App creds on the
/// connection are never clobbered.
pub async fn embed_byo_oauth_client_on_connection(
    db: &Database,
    keys: &EncryptionKeys,
    connection_id: &str,
    client_id: &str,
    client_secret: Option<&str>,
) -> AppResult<()> {
    use super::credential_record_service as records;
    let raw = db
        .collection::<bson::Document>(COLLECTION_NAME)
        .find_one(doc! {
            "connection_id":connection_id,"user_oauth_client_id_encrypted":bson::Bson::Null,
            "status":{"$nin":["revoked","failed"]}
        })
        .await?
        .ok_or_else(|| {
            AppError::Conflict("BYO connection changed before credential admission".into())
        })?;
    let key: UserApiKey = bson::from_document(raw.clone())
        .map_err(|_| AppError::Internal("Invalid credential storage".into()))?;
    let mut versions = key.secret_context_versions.clone();
    let mut fields = byo_client_fields(keys, &key, &mut versions, client_id, client_secret).await?;
    fields.insert("updated_at", bson::DateTime::from_chrono(Utc::now()));
    let result = super::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
        .update_one(
            records::exact_source_filter(COLLECTION_NAME, &raw)?,
            doc! {"$set":fields},
        )
        .await?;
    if result.matched_count != 1 {
        return Err(AppError::Conflict(
            "BYO connection changed before credential admission".into(),
        ));
    }
    Ok(())
}

async fn byo_client_fields(
    keys: &EncryptionKeys,
    key: &UserApiKey,
    versions: &mut std::collections::BTreeMap<String, u8>,
    client_id: &str,
    client_secret: Option<&str>,
) -> AppResult<bson::Document> {
    use super::credential_record_service as records;
    let cid = records::encrypt(
        keys,
        COLLECTION_NAME,
        &key.id,
        &key.user_id,
        "user_oauth_client_id_encrypted",
        client_id.as_bytes(),
    )
    .await?;
    records::mark_version(versions, keys, "user_oauth_client_id_encrypted");
    let secret = match client_secret {
        Some(value) => {
            let encrypted = records::encrypt(
                keys,
                COLLECTION_NAME,
                &key.id,
                &key.user_id,
                "user_oauth_client_secret_encrypted",
                value.as_bytes(),
            )
            .await?;
            records::mark_version(versions, keys, "user_oauth_client_secret_encrypted");
            Some(encrypted)
        }
        None => {
            versions.remove("user_oauth_client_secret_encrypted");
            None
        }
    };
    Ok(doc! {
        "user_oauth_client_id_encrypted":optional_binary_bson(Some(&cid)),
        "user_oauth_client_secret_encrypted":optional_binary_bson(secret.as_ref()),
        "secret_context_versions":bson::to_bson(versions).map_err(|_|AppError::Internal("Invalid credential version map".into()))?,
    })
}

fn optional_string_bson(value: Option<&str>) -> bson::Bson {
    match value {
        Some(text) => bson::Bson::String(text.to_string()),
        None => bson::Bson::Null,
    }
}

fn optional_datetime_bson(value: Option<chrono::DateTime<chrono::Utc>>) -> bson::Bson {
    match value {
        Some(dt) => bson::Bson::DateTime(bson::DateTime::from_chrono(dt)),
        None => bson::Bson::Null,
    }
}

/// Update label or rotate credential.
pub async fn update_api_key(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    key_id: &str,
    label: Option<&str>,
    credential: Option<&str>,
) -> AppResult<()> {
    if label.is_none() && credential.is_none() {
        return Err(AppError::BadRequest(
            "At least one field must be provided".to_string(),
        ));
    }

    use super::credential_record_service as records;
    let raw = db
        .collection::<bson::Document>(COLLECTION_NAME)
        .find_one(doc! {"_id":key_id,"user_id":user_id})
        .await?
        .ok_or_else(|| AppError::NotFound("API key not found".into()))?;
    let existing: UserApiKey = bson::from_document(raw.clone())
        .map_err(|_| AppError::Internal("Invalid credential storage".into()))?;
    let mut versions = existing.secret_context_versions.clone();
    let predicate = records::exact_source_filter(COLLECTION_NAME, &raw)?;
    let mut set_doc = doc! {
        "updated_at": bson::DateTime::from_chrono(Utc::now()),
    };

    if let Some(l) = label {
        if l.is_empty() || l.len() > 200 {
            return Err(AppError::ValidationError(
                "Label must be between 1 and 200 characters".to_string(),
            ));
        }
        set_doc.insert("label", l);
    }

    if let Some(cred) = credential {
        if existing.credential_type == "node_managed" {
            return Err(AppError::BadRequest(
                "Credential is managed on the node agent. Update it on the node instead."
                    .to_string(),
            ));
        }
        if existing.credential_type == "ssh_certificate" {
            return Err(AppError::SshAuthModeUnsupportedForOperation(
                "ssh_certificate credentials are rotated through the SSH certificate flow"
                    .to_string(),
            ));
        }

        if cred.is_empty() {
            return Err(AppError::ValidationError(
                "Credential must not be empty".to_string(),
            ));
        }
        if cred.len() > MAX_CREDENTIAL_LENGTH {
            return Err(AppError::ValidationError(format!(
                "Credential exceeds maximum length of {MAX_CREDENTIAL_LENGTH} bytes"
            )));
        }
        let field = if existing.credential_type == "oauth2" {
            "access_token_encrypted"
        } else {
            "credential_encrypted"
        };
        let encrypted = records::encrypt(
            encryption_keys,
            COLLECTION_NAME,
            &existing.id,
            &existing.user_id,
            field,
            cred.as_bytes(),
        )
        .await?;
        records::mark_version(&mut versions, encryption_keys, field);
        let encrypted_bson = bson::Binary {
            subtype: bson::spec::BinarySubtype::Generic,
            bytes: encrypted,
        };
        if existing.credential_type == "oauth2" {
            set_doc.insert("credential_encrypted", bson::Bson::Null);
            set_doc.insert("access_token_encrypted", encrypted_bson);
            set_doc.insert("refresh_token_encrypted", bson::Bson::Null);
            versions.remove("credential_encrypted");
            versions.remove("refresh_token_encrypted");
            set_doc.insert("expires_at", bson::Bson::Null);
            set_doc.insert("token_scopes", bson::Bson::Null);
        } else {
            set_doc.insert("credential_encrypted", encrypted_bson);
            // A rotation replaces the durable credential. Any cached access
            // token minted from the old value must be discarded immediately.
            set_doc.insert("access_token_encrypted", bson::Bson::Null);
            versions.remove("access_token_encrypted");
            set_doc.insert("expires_at", bson::Bson::Null);
        }
        set_doc.insert("status", "active");
        set_doc.insert("error_message", bson::Bson::Null);
        set_doc.insert(records::VERSIONS,doc! {"$literal":bson::to_bson(&versions).map_err(|_|AppError::Internal("Invalid credential version map".into()))?});
        if let Some(label) = label {
            set_doc.insert("label", doc! {"$literal":label});
        }
        set_doc.insert("credential_epoch", credential_epoch_add_expr());
    }

    let result = if credential.is_some() {
        crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
            .update_one(predicate, vec![doc! { "$set": set_doc }])
            .await?
    } else {
        crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
            .update_one(predicate, doc! { "$set": set_doc })
            .await?
    };

    if result.matched_count == 0 {
        return Err(AppError::NotFound("API key not found".to_string()));
    }

    if credential.is_some()
        && let Some(encrypted) = existing.credential_encrypted.as_deref()
        && let Ok(plaintext) = records::CredentialRecord::key(&existing)
            .decrypt(encryption_keys, "credential_encrypted", encrypted)
            .await
    {
        super::provider_token_exchange_service::retire_credential(&plaintext).await;
    }

    Ok(())
}

/// Atomic conditional revoke used by the `only_if_pending=true`
/// cleanup path. Flips status `pending_auth -> revoked` in a
/// single MongoDB update with the status in the filter, so the
/// provider OAuth/device-code callback cannot slip a
/// `pending_auth -> active` write in between our status read and
/// the destructive update. Returns `Ok(true)` when the revoke
/// happened, `Ok(false)` when the status had already changed
/// (callback won the race — leave the newly-authorized credential
/// alone). Returns `NotFound` if the record does not exist at all.
#[cfg(test)]
async fn revoke_api_key_if_pending(db: &Database, user_id: &str, key_id: &str) -> AppResult<bool> {
    super::service_history::transaction::run(db, async |tx| {
        super::api_key_mutation_service::transaction_result(
            claim_api_key_if_pending(db, user_id, key_id, tx).await,
        )
    })
    .await
    .map(|claimed| claimed.is_some())
    .map_err(super::api_key_mutation_service::map_transaction_error)
}

pub(super) async fn claim_api_key_if_pending(
    db: &Database,
    user_id: &str,
    key_id: &str,
    tx: &mut super::service_history::transaction::Transaction,
) -> AppResult<Option<UserApiKey>> {
    // Verify the key exists and belongs to this user before the
    // conditional update, so `matched_count == 0` on the main
    // update can be unambiguously interpreted as "status already
    // changed" (not "key doesn't exist").
    let existing = crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
        .find_one(doc! { "_id": key_id, "user_id": user_id })
        .session(&mut *tx)
        .await?;
    if existing.is_none() {
        return Err(AppError::NotFound("API key not found".to_string()));
    }

    let claimed = crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
        .find_one_and_update(
            doc! {
                "_id": key_id,
                "user_id": user_id,
                "status": { "$in": ["pending_auth"] },
            },
            doc! {
                "$set": {
                    "status": "revoked",
                    "credential_encrypted": bson::Bson::Null,
                    "access_token_encrypted": bson::Bson::Null,
                    "refresh_token_encrypted": bson::Bson::Null,
                    "updated_at": bson::DateTime::from_chrono(Utc::now()),
                    // Defense-in-depth against a late OAuth /
                    // device-code callback racing this revoke.
                    // `sync_provider_token_to_api_keys` already
                    // filters out `status: "revoked"`, but
                    // clearing the provider link here means the
                    // callback's find() can't locate this row
                    // at all — so even if the status filter
                    // were ever removed by mistake, the
                    // revoked key stays revoked.
                    "provider_config_id": bson::Bson::Null,
                }
            },
        )
        .return_document(ReturnDocument::Before)
        .session(tx)
        .await?;

    Ok(claimed)
}

/// Whether an active service outside `excluded_service_ids` references a key.
pub async fn api_key_in_use(
    db: &mongodb::Database,
    user_id: &str,
    key_id: &str,
    excluded_service_ids: &[String],
) -> AppResult<bool> {
    let mut filter = doc! {
        "user_id": user_id,
        "api_key_id": key_id,
        "is_active": true,
    };
    if !excluded_service_ids.is_empty() {
        filter.insert("_id", doc! { "$nin": excluded_service_ids });
    }
    let ref_count =
        crate::services::service_history::collection::<mongodb::bson::Document>(db, USER_SERVICES)
            .count_documents(filter)
            .await?;
    Ok(ref_count > 0)
}

/// Verify that no active service outside `excluded_service_ids` references a key.
pub async fn ensure_api_key_not_in_use(
    db: &mongodb::Database,
    user_id: &str,
    key_id: &str,
    excluded_service_ids: &[String],
) -> AppResult<()> {
    if api_key_in_use(db, user_id, key_id, excluded_service_ids).await? {
        return Err(AppError::Conflict(
            "API key is in use by active services".to_string(),
        ));
    }
    Ok(())
}

/// Atomically claim a key for deletion and return its exact pre-image.
pub async fn claim_api_key(
    db: &mongodb::Database,
    user_id: &str,
    key_id: &str,
) -> AppResult<Option<UserApiKey>> {
    Ok(
        crate::services::service_history::collection::<UserApiKey>(db, COLLECTION_NAME)
            .find_one_and_delete(doc! { "_id": key_id, "user_id": user_id })
            .await?,
    )
}

pub async fn cleanup_claimed_api_key(
    db: &mongodb::Database,
    user_id: &str,
    key_id: &str,
) -> AppResult<()> {
    // Active references are rejected before a key can be claimed. Preserve
    // inactive references: the UserService aggregate still requires a
    // credential, and retaining the id lets management paths expose the
    // explicit degraded state and block Enable until it is reconnected.
    agent_binding_service::cleanup_bindings_for_credential(db, user_id, key_id).await?;
    Ok(())
}

/// Delete an API key. Fails if any active UserService references it.
pub async fn delete_api_key(db: &mongodb::Database, user_id: &str, key_id: &str) -> AppResult<()> {
    // Verify ownership
    let _ = get_api_key(db, user_id, key_id).await?;

    ensure_api_key_not_in_use(db, user_id, key_id, &[]).await?;
    claim_api_key(db, user_id, key_id)
        .await?
        .ok_or_else(|| AppError::NotFound("API key not found".to_string()))?;

    // Cascade-clean any agent service bindings that used this credential
    // as an override. Without this, the Agent Key detail page keeps the
    // row around with the credential label degraded to a raw UUID
    // (issue #324). Safe to run after delete because bindings are keyed
    // by `user_api_key_id` and don't need the credential row to exist.
    cleanup_claimed_api_key(db, user_id, key_id).await?;

    Ok(())
}

/// Advance last_used_at without changing the edit timestamp (called from proxy).
pub async fn touch_last_used(db: &mongodb::Database, key_id: &str) {
    let _ = crate::services::service_history::mutation::touch_credential_usage(db, key_id).await;
}

#[cfg(test)]
mod tests {
    use crate::services::credential_record_service::fixtures;
    use chrono::Utc;
    use mongodb::bson::{self, doc};
    use mongodb::{IndexModel, options::IndexOptions};

    use super::{
        OAUTH_STATES, USER_PROVIDER_TOKENS, fail_connection_placeholder,
        fail_pending_placeholders_for_provider, has_server_credential,
        reconcile_pending_oauth_placeholder, sync_provider_token_to_api_keys,
        sync_provider_token_to_api_keys_after_authorization, write_oauth_tokens_to_key,
    };
    use crate::models::oauth_state::OAuthState;
    use crate::models::user_api_key::UserApiKey;
    use crate::models::user_provider_token::UserProviderToken;
    use crate::test_utils::{
        connect_test_database, connect_transaction_test_database, test_encryption_keys,
    };
    use chrono::Duration;
    use uuid::Uuid;

    fn sample_key(credential_type: &str) -> UserApiKey {
        UserApiKey {
            secret_context_versions: Default::default(),
            oauth_app_observation: None,
            credential_source: None,
            id: "key-1".to_string(),
            user_id: "user-1".to_string(),
            label: "Sample".to_string(),
            credential_type: credential_type.to_string(),
            credential_encrypted: None,
            access_token_encrypted: None,
            refresh_token_encrypted: None,
            token_scopes: None,
            expires_at: None,
            provider_config_id: Some("provider-1".to_string()),
            connection_id: None,
            oauth_attempt_nonce: None,
            user_oauth_client_id_encrypted: None,
            user_oauth_client_secret_encrypted: None,
            status: "active".to_string(),
            last_used_at: None,
            last_authorized_at: None,
            error_message: None,
            source: Some("user_created".to_string()),
            source_id: None,
            credential_epoch: 1,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn provider_key(
        key_id: &str,
        user_id: &str,
        provider_id: &str,
        status: &str,
        credential_type: &str,
    ) -> UserApiKey {
        let mut key = sample_key(credential_type);
        key.id = key_id.to_string();
        key.user_id = user_id.to_string();
        key.provider_config_id = Some(provider_id.to_string());
        key.status = status.to_string();
        key
    }

    async fn get_key(db: &mongodb::Database, key_id: &str) -> UserApiKey {
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .find_one(doc! { "_id": key_id })
            .await
            .unwrap()
            .unwrap()
    }

    async fn provider_copy_fixture() -> (mongodb::Database, UserProviderToken) {
        let db = connect_transaction_test_database("provider_copy").await;
        db.collection::<bson::Document>(super::COLLECTION_NAME)
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "source": 1, "source_id": 1 })
                    .options(
                        IndexOptions::builder()
                            .unique(true)
                            .partial_filter_expression(doc! {
                                "source_id": { "$type": "string" }
                            })
                            .build(),
                    )
                    .build(),
            )
            .await
            .unwrap();
        let token = provider_token(&Uuid::new_v4().to_string(), &Uuid::new_v4().to_string()).await;
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(&token)
            .await
            .unwrap();
        (db, token)
    }

    async fn copy_token(
        db: &mongodb::Database,
        token: &UserProviderToken,
        owner: &str,
    ) -> crate::errors::AppResult<UserApiKey> {
        super::create_api_key_from_provider_token(
            db,
            &test_encryption_keys(),
            owner,
            "Provider copy",
            &token.provider_config_id,
            token,
        )
        .await
    }

    #[test]
    fn detects_server_credential_for_oauth_keys() {
        let mut key = sample_key("oauth2");
        assert!(!has_server_credential(&key));
        key.access_token_encrypted = Some(vec![1, 2, 3]);
        assert!(has_server_credential(&key));
    }

    #[test]
    fn node_managed_keys_never_report_server_credentials() {
        let mut key = sample_key("node_managed");
        key.credential_encrypted = Some(vec![1, 2, 3]);
        key.access_token_encrypted = Some(vec![4, 5, 6]);
        assert!(!has_server_credential(&key));
    }

    #[tokio::test]
    async fn sync_provider_token_uses_effective_org_owner() {
        let Some(db) = connect_test_database("user_api_key_sync_org").await else {
            eprintln!("skipping user_api_key_service integration test: no local MongoDB available");
            return;
        };

        let now = Utc::now();
        let admin_id = uuid::Uuid::new_v4().to_string();
        let org_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let api_key_id = uuid::Uuid::new_v4().to_string();

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(UserApiKey {
                secret_context_versions: Default::default(),
                oauth_app_observation: None,
                credential_source: None,
                id: api_key_id.clone(),
                user_id: org_id.clone(),
                label: "Org Codex".to_string(),
                credential_type: "oauth2".to_string(),
                credential_encrypted: None,
                access_token_encrypted: None,
                refresh_token_encrypted: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: Some(provider_id.clone()),
                connection_id: None,
                oauth_attempt_nonce: None,
                user_oauth_client_id_encrypted: None,
                user_oauth_client_secret_encrypted: None,
                status: "pending_auth".to_string(),
                last_used_at: None,
                last_authorized_at: None,
                error_message: None,
                source: Some("user_created".to_string()),
                source_id: None,
                created_at: now,
                updated_at: now,
                credential_epoch: 1,
            })
            .await
            .unwrap();

        let token_id = uuid::Uuid::new_v4().to_string();
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(UserProviderToken {
                secret_context_versions: Default::default(),
                id: token_id.clone(),
                user_id: org_id.clone(),
                provider_config_id: provider_id.clone(),
                connection_id: None,
                credential_user_id: None,
                token_type: "oauth2".to_string(),
                access_token_encrypted: Some(
                    fixtures::token(
                        &token_id,
                        &org_id,
                        "access_token_encrypted",
                        b"fixture-access",
                    )
                    .await,
                ),
                refresh_token_encrypted: Some(
                    fixtures::token(
                        &token_id,
                        &org_id,
                        "refresh_token_encrypted",
                        b"fixture-refresh",
                    )
                    .await,
                ),
                token_scopes: Some("openid profile".to_string()),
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
            })
            .await
            .unwrap();

        sync_provider_token_to_api_keys(&db, &test_encryption_keys(), &admin_id, &provider_id)
            .await
            .unwrap();
        let key_after_admin_sync = db
            .collection::<UserApiKey>(super::COLLECTION_NAME)
            .find_one(doc! { "_id": &api_key_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(key_after_admin_sync.status, "pending_auth");
        assert!(key_after_admin_sync.access_token_encrypted.is_none());

        sync_provider_token_to_api_keys(&db, &test_encryption_keys(), &org_id, &provider_id)
            .await
            .unwrap();
        let key_after_org_sync = db
            .collection::<UserApiKey>(super::COLLECTION_NAME)
            .find_one(doc! { "_id": &api_key_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(key_after_org_sync.status, "active");
        assert_key_secret(
            &key_after_org_sync,
            "access_token_encrypted",
            b"fixture-access",
        )
        .await;
        assert_key_secret(
            &key_after_org_sync,
            "refresh_token_encrypted",
            b"fixture-refresh",
        )
        .await;
    }

    #[tokio::test]
    async fn sync_provider_token_does_not_reactivate_failed_key() {
        let Some(db) = connect_test_database("user_api_key_sync_skips_failed").await else {
            eprintln!("skipping user_api_key_service integration test: no local MongoDB available");
            return;
        };

        let now = Utc::now();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();

        let mut key = provider_key(&key_id, &user_id, &provider_id, "failed", "oauth2");
        key.error_message = Some("access_denied".to_string());
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(key)
            .await
            .unwrap();

        let token_id = uuid::Uuid::new_v4().to_string();
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(UserProviderToken {
                secret_context_versions: Default::default(),
                id: token_id.clone(),
                user_id: user_id.clone(),
                provider_config_id: provider_id.clone(),
                connection_id: None,
                credential_user_id: None,
                token_type: "oauth2".to_string(),
                access_token_encrypted: Some(
                    fixtures::token(
                        &token_id,
                        &user_id,
                        "access_token_encrypted",
                        b"fixture-access",
                    )
                    .await,
                ),
                refresh_token_encrypted: Some(
                    fixtures::token(
                        &token_id,
                        &user_id,
                        "refresh_token_encrypted",
                        b"fixture-refresh",
                    )
                    .await,
                ),
                token_scopes: Some("openid profile".to_string()),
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
            })
            .await
            .unwrap();

        sync_provider_token_to_api_keys(&db, &test_encryption_keys(), &user_id, &provider_id)
            .await
            .unwrap();

        let key_after_sync = get_key(&db, &key_id).await;
        assert_eq!(key_after_sync.status, "failed");
        assert_eq!(
            key_after_sync.error_message.as_deref(),
            Some("access_denied")
        );
        assert!(key_after_sync.access_token_encrypted.is_none());
    }

    #[tokio::test]
    async fn fail_pending_placeholders_for_provider_marks_pending_match_failed() {
        let Some(db) = connect_test_database("user_api_key_fail_provider_pending_matches").await
        else {
            eprintln!("skipping user_api_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let key_1 = uuid::Uuid::new_v4().to_string();
        let key_2 = uuid::Uuid::new_v4().to_string();

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_many(vec![
                provider_key(&key_1, &user_id, &provider_id, "pending_auth", "oauth2"),
                provider_key(&key_2, &user_id, &provider_id, "pending_auth", "oauth2"),
            ])
            .await
            .unwrap();

        let failed =
            fail_pending_placeholders_for_provider(&db, &user_id, &provider_id, "access_denied")
                .await
                .unwrap();

        assert_eq!(failed, 2);
        let key_1 = get_key(&db, &key_1).await;
        let key_2 = get_key(&db, &key_2).await;
        assert_eq!(key_1.status, "failed");
        assert_eq!(key_1.error_message.as_deref(), Some("access_denied"));
        assert_eq!(key_2.status, "failed");
        assert_eq!(key_2.error_message.as_deref(), Some("access_denied"));
    }

    #[tokio::test]
    async fn fail_pending_placeholders_for_provider_skips_active() {
        let Some(db) = connect_test_database("user_api_key_fail_provider_skips_active").await
        else {
            eprintln!("skipping user_api_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let active_key = uuid::Uuid::new_v4().to_string();
        let pending_key = uuid::Uuid::new_v4().to_string();

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_many(vec![
                provider_key(&active_key, &user_id, &provider_id, "active", "oauth2"),
                provider_key(
                    &pending_key,
                    &user_id,
                    &provider_id,
                    "pending_auth",
                    "oauth2",
                ),
            ])
            .await
            .unwrap();

        let failed =
            fail_pending_placeholders_for_provider(&db, &user_id, &provider_id, "access_denied")
                .await
                .unwrap();

        assert_eq!(failed, 1);
        assert_eq!(get_key(&db, &active_key).await.status, "active");
        assert_eq!(get_key(&db, &pending_key).await.status, "failed");
    }

    #[tokio::test]
    async fn fail_pending_placeholders_for_provider_skips_node_managed() {
        let Some(db) = connect_test_database("user_api_key_fail_provider_skips_node_managed").await
        else {
            eprintln!("skipping user_api_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let node_key = uuid::Uuid::new_v4().to_string();
        let oauth_key = uuid::Uuid::new_v4().to_string();

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_many(vec![
                provider_key(
                    &node_key,
                    &user_id,
                    &provider_id,
                    "pending_auth",
                    "node_managed",
                ),
                provider_key(&oauth_key, &user_id, &provider_id, "pending_auth", "oauth2"),
            ])
            .await
            .unwrap();

        let failed =
            fail_pending_placeholders_for_provider(&db, &user_id, &provider_id, "access_denied")
                .await
                .unwrap();

        assert_eq!(failed, 1);
        assert_eq!(get_key(&db, &node_key).await.status, "pending_auth");
        assert_eq!(get_key(&db, &oauth_key).await.status, "failed");
    }

    #[tokio::test]
    async fn fail_pending_placeholders_for_provider_no_matches_returns_zero() {
        let Some(db) = connect_test_database("user_api_key_fail_provider_no_matches").await else {
            eprintln!("skipping user_api_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();

        let failed =
            fail_pending_placeholders_for_provider(&db, &user_id, &provider_id, "access_denied")
                .await
                .unwrap();

        assert_eq!(failed, 0);
    }

    #[test]
    fn has_server_credential_for_bearer_key() {
        let mut key = sample_key("bearer");
        assert!(!has_server_credential(&key));
        key.credential_encrypted = Some(vec![10, 20]);
        assert!(has_server_credential(&key));
    }

    #[test]
    fn has_server_credential_empty_vec_means_no_credential() {
        let mut key = sample_key("api_key");
        key.credential_encrypted = Some(vec![]);
        assert!(!has_server_credential(&key));
    }

    #[test]
    fn ssh_certificate_keys_never_report_server_credentials() {
        let mut key = sample_key("ssh_certificate");
        key.credential_encrypted = Some(vec![1]);
        key.access_token_encrypted = Some(vec![2]);
        assert!(!has_server_credential(&key));
    }

    #[tokio::test]
    async fn list_api_keys_returns_empty_for_unknown_user() {
        let Some(db) = connect_test_database("user_api_key_ext_list_empty").await else {
            return;
        };
        let keys = super::list_api_keys(&db, "nonexistent-user").await.unwrap();
        assert!(keys.is_empty());
    }

    #[tokio::test]
    async fn create_api_key_validates_empty_label() {
        let Some(db) = connect_test_database("user_api_key_ext_empty_label").await else {
            return;
        };
        let enc = test_encryption_keys();
        let err = super::create_api_key(
            &db,
            &enc,
            "user-1",
            super::CreateApiKeyParams {
                label: "",
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "active",
                source: None,
                source_id: None,
            },
        )
        .await
        .expect_err("empty label should fail");
        assert!(matches!(err, crate::errors::AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn create_api_key_validates_invalid_credential_type() {
        let Some(db) = connect_test_database("user_api_key_ext_bad_type").await else {
            return;
        };
        let enc = test_encryption_keys();
        let err = super::create_api_key(
            &db,
            &enc,
            "user-1",
            super::CreateApiKeyParams {
                label: "Test",
                credential_type: "unknown_type",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "active",
                source: None,
                source_id: None,
            },
        )
        .await
        .expect_err("invalid type should fail");
        assert!(matches!(err, crate::errors::AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn create_api_key_validates_invalid_status() {
        let Some(db) = connect_test_database("user_api_key_ext_bad_status").await else {
            return;
        };
        let enc = test_encryption_keys();
        let err = super::create_api_key(
            &db,
            &enc,
            "user-1",
            super::CreateApiKeyParams {
                label: "Test",
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "invalid_status",
                source: None,
                source_id: None,
            },
        )
        .await
        .expect_err("invalid status should fail");
        assert!(matches!(err, crate::errors::AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn create_api_key_rejects_mismatched_oauth_client_pair() {
        let Some(db) = connect_test_database("user_api_key_ext_oauth_pair").await else {
            return;
        };
        let enc = test_encryption_keys();
        let err = super::create_api_key(
            &db,
            &enc,
            "user-1",
            super::CreateApiKeyParams {
                label: "Test",
                credential_type: "oauth2",
                credential: "",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: None,
                oauth_client_id: Some("client-id"),
                oauth_client_secret: None,
                status: "pending_auth",
                source: None,
                source_id: None,
            },
        )
        .await
        .expect_err("mismatched pair should fail");
        assert!(matches!(err, crate::errors::AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn create_and_get_api_key_round_trips() {
        let Some(db) = connect_test_database("user_api_key_ext_roundtrip").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "My Key",
                credential_type: "api_key",
                credential: "secret-value",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "active",
                source: Some("user_created"),
                source_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(key.label, "My Key");
        assert_eq!(key.credential_type, "api_key");
        assert!(key.credential_encrypted.is_some());

        let fetched = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(fetched.id, key.id);

        let listed = super::list_api_keys(&db, &user_id).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, key.id);
    }

    #[tokio::test]
    async fn get_api_key_rejects_wrong_user() {
        let Some(db) = connect_test_database("user_api_key_ext_wrong_user").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Mine",
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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
        let err = super::get_api_key(&db, "other-user", &key.id)
            .await
            .expect_err("wrong user should 404");
        assert!(matches!(err, crate::errors::AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn delete_api_key_works_when_not_referenced() {
        let Some(db) = connect_test_database("user_api_key_ext_delete").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Deletable",
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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
        super::delete_api_key(&db, &user_id, &key.id).await.unwrap();
        let err = super::get_api_key(&db, &user_id, &key.id)
            .await
            .expect_err("should be gone");
        assert!(matches!(err, crate::errors::AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn update_api_key_rotates_label() {
        let Some(db) = connect_test_database("user_api_key_ext_update").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Old Label",
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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
        super::update_api_key(&db, &enc, &user_id, &key.id, Some("New Label"), None)
            .await
            .unwrap();
        let updated = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(updated.label, "New Label");
    }

    #[tokio::test]
    async fn update_api_key_rejects_empty_body() {
        let Some(db) = connect_test_database("user_api_key_ext_update_empty").await else {
            return;
        };
        let enc = test_encryption_keys();
        let err = super::update_api_key(&db, &enc, "user", "key", None, None)
            .await
            .expect_err("no fields should fail");
        assert!(matches!(err, crate::errors::AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn write_oauth_tokens_to_key_writes_to_matching_connection() {
        let Some(db) = connect_test_database("user_api_key_ext_write_oauth").await else {
            return;
        };
        let enc = test_encryption_keys();
        let connection_id = uuid::Uuid::new_v4().to_string();
        let user_id = uuid::Uuid::new_v4().to_string();
        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "OAuth Key",
                credential_type: "oauth2",
                credential: "",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: Some(&connection_id),
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "pending_auth",
                source: None,
                source_id: None,
            },
        )
        .await
        .unwrap();
        write_oauth_tokens_to_key(
            &db,
            &enc,
            &connection_id,
            "fresh-access",
            Some("fresh-refresh"),
            Some("openid"),
            None,
            Some(super::OAuthAppSource::Platform),
        )
        .await
        .unwrap();
        let updated = get_key(&db, &key.id).await;
        assert_eq!(updated.status, "active");
        assert!(updated.access_token_encrypted.is_some());
        assert_eq!(updated.credential_epoch, 2);
        let observed = updated.oauth_app_observation.as_ref().unwrap();
        assert_eq!(observed.source, "platform");
        assert_eq!(observed.credential_epoch, updated.credential_epoch);
        assert_eq!(Some(observed.observed_at), updated.last_authorized_at);
        assert_eq!(updated.credential_source, key.credential_source);

        // An unstamped replacement must clear the previous observation.
        write_oauth_tokens_to_key(
            &db,
            &enc,
            &connection_id,
            "replacement",
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let replaced = get_key(&db, &key.id).await;
        assert_eq!(replaced.credential_epoch, 3);
        assert!(replaced.oauth_app_observation.is_none());
    }

    fn live_oauth_state(user_id: &str, provider_id: &str) -> OAuthState {
        live_oauth_state_full(user_id, None, provider_id)
    }

    fn live_oauth_state_for_org(actor_id: &str, org_id: &str, provider_id: &str) -> OAuthState {
        live_oauth_state_full(actor_id, Some(org_id), provider_id)
    }

    fn live_oauth_state_full(
        actor_id: &str,
        target_user_id: Option<&str>,
        provider_id: &str,
    ) -> OAuthState {
        let now = Utc::now();
        OAuthState {
            image_consent: None,
            apex_issuing_app: None,
            apex_revision: None,
            launch_proof_hash: None,
            pending_callback: None,
            history_context: crate::services::service_history::context::current(),
            id: uuid::Uuid::new_v4().to_string(),
            user_id: actor_id.to_string(),
            provider_config_id: provider_id.to_string(),
            code_verifier: None,
            device_code_encrypted: None,
            user_code_encrypted: None,
            poll_interval: None,
            last_polled_at: None,
            target_user_id: target_user_id.map(str::to_string),
            credential_user_id: None,
            redirect_path: None,
            app_return_uri: None,
            flow_kind: None,
            attempt_nonce: None,
            connection_id: None,
            connect_link_id: None,
            authorization_nonce: None,
            consumed: false,
            expires_at: now + Duration::minutes(10),
            created_at: now,
        }
    }

    async fn assert_key_secret(row: &UserApiKey, field: &str, expected: &[u8]) {
        let ciphertext = match field {
            "credential_encrypted" => row.credential_encrypted.as_deref(),
            "access_token_encrypted" => row.access_token_encrypted.as_deref(),
            "refresh_token_encrypted" => row.refresh_token_encrypted.as_deref(),
            _ => panic!("unsupported test field"),
        }
        .unwrap();
        let value = crate::services::credential_record_service::CredentialRecord::key(row)
            .decrypt(&test_encryption_keys(), field, ciphertext)
            .await
            .unwrap();
        assert_eq!(value.as_slice(), expected);
    }

    async fn provider_token(user_id: &str, provider_id: &str) -> UserProviderToken {
        let now = Utc::now();
        let token_id = uuid::Uuid::new_v4().to_string();
        UserProviderToken {
            secret_context_versions: Default::default(),
            id: token_id.clone(),
            user_id: user_id.to_string(),
            provider_config_id: provider_id.to_string(),
            connection_id: None,
            credential_user_id: None,
            token_type: "oauth2".to_string(),
            access_token_encrypted: Some(
                fixtures::token(
                    &token_id,
                    user_id,
                    "access_token_encrypted",
                    b"fixture-access",
                )
                .await,
            ),
            refresh_token_encrypted: Some(
                fixtures::token(
                    &token_id,
                    user_id,
                    "refresh_token_encrypted",
                    b"fixture-refresh",
                )
                .await,
            ),
            token_scopes: Some("openid profile".to_string()),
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
        }
    }

    /// Issue #653 success path: a `UserProviderToken` lands but the original
    /// callback's sync didn't update this placeholder. The next wizard poll
    /// triggers reconcile, which re-runs sync and brings the row to `active`.
    /// The token must be FRESHER than the placeholder for promotion (see the
    /// regression test `reconcile_does_not_resurrect_placeholder_with_stale_
    /// token` for why).
    #[tokio::test]
    async fn reconcile_promotes_pending_to_active_when_fresh_token_lands() {
        let Some(db) = connect_test_database("user_api_key_reconcile_promotes").await else {
            eprintln!("skipping user_api_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();
        let placeholder_at = Utc::now() - Duration::seconds(30);

        let mut placeholder =
            provider_key(&key_id, &user_id, &provider_id, "pending_auth", "oauth2");
        placeholder.created_at = placeholder_at;
        placeholder.updated_at = placeholder_at;
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(placeholder)
            .await
            .unwrap();
        // Token created AFTER the placeholder — simulates the OAuth callback
        // landing a fresh token that the original sync missed (race / silent
        // sync error).
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(provider_token(&user_id, &provider_id).await)
            .await
            .unwrap();

        reconcile_pending_oauth_placeholder(&db, &test_encryption_keys(), &user_id, &key_id)
            .await
            .unwrap();

        let key = get_key(&db, &key_id).await;
        assert_eq!(key.status, "active");
        assert_key_secret(&key, "access_token_encrypted", b"fixture-access").await;
        assert_key_secret(&key, "refresh_token_encrypted", b"fixture-refresh").await;
    }

    /// Regression test for the local-test bug we hit on first ship: a user
    /// who previously connected the provider has a stale `UserProviderToken`
    /// row from that earlier OAuth. When they start a NEW OAuth attempt, a
    /// fresh `pending_auth` placeholder is created; the wizard polls; the
    /// reconcile must NOT use the stale token to flip the placeholder to
    /// active. Otherwise the wizard reports "Done" before the user has even
    /// completed the in-flight consent on the provider page.
    #[tokio::test]
    async fn reconcile_does_not_resurrect_placeholder_with_stale_token() {
        let Some(db) = connect_test_database("user_api_key_reconcile_skips_stale_token").await
        else {
            eprintln!("skipping user_api_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();

        // Stale token from a previous OAuth (10 minutes ago).
        let mut stale_token = provider_token(&user_id, &provider_id).await;
        let stale_at = Utc::now() - Duration::minutes(10);
        stale_token.created_at = stale_at;
        stale_token.updated_at = stale_at;
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(stale_token)
            .await
            .unwrap();

        // Fresh placeholder for a new OAuth attempt (just now). User is
        // currently on the provider's consent page; OAuth has NOT completed.
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(provider_key(
                &key_id,
                &user_id,
                &provider_id,
                "pending_auth",
                "oauth2",
            ))
            .await
            .unwrap();
        // A live OAuth state (the in-flight attempt) keeps the abandon-fail
        // pass from firing, so this test is purely about Pass 1 behaviour.
        db.collection::<OAuthState>(OAUTH_STATES)
            .insert_one(live_oauth_state(&user_id, &provider_id))
            .await
            .unwrap();

        reconcile_pending_oauth_placeholder(&db, &test_encryption_keys(), &user_id, &key_id)
            .await
            .unwrap();

        let key = get_key(&db, &key_id).await;
        assert_eq!(
            key.status, "pending_auth",
            "stale token must not retroactively promote a fresh placeholder"
        );
        assert!(key.access_token_encrypted.is_none());
    }

    /// Issue #653 cancel/deny path: user closed the Lark page or denied
    /// without redirecting back with `?error=`. No callback ever arrives, no
    /// OAuth state remains. Reconcile flips the placeholder to `failed` so
    /// the wizard's next poll exits with an actionable message instead of
    /// hanging until the 5-minute deadline.
    #[tokio::test]
    async fn reconcile_marks_failed_when_no_live_oauth_state() {
        let Some(db) = connect_test_database("user_api_key_reconcile_fails_abandoned").await else {
            eprintln!("skipping user_api_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(provider_key(
                &key_id,
                &user_id,
                &provider_id,
                "pending_auth",
                "oauth2",
            ))
            .await
            .unwrap();

        reconcile_pending_oauth_placeholder(&db, &test_encryption_keys(), &user_id, &key_id)
            .await
            .unwrap();

        let key = get_key(&db, &key_id).await;
        assert_eq!(key.status, "failed");
        assert!(
            key.error_message
                .as_deref()
                .is_some_and(|m| m.contains("timed out") || m.contains("cancelled"))
        );
    }

    /// Don't fail prematurely while the OAuth flow is still in flight.
    /// A live OAuth state means the user is mid-consent on the provider page.
    #[tokio::test]
    async fn reconcile_keeps_pending_when_oauth_state_still_alive() {
        let Some(db) = connect_test_database("user_api_key_reconcile_keeps_pending").await else {
            eprintln!("skipping user_api_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(provider_key(
                &key_id,
                &user_id,
                &provider_id,
                "pending_auth",
                "oauth2",
            ))
            .await
            .unwrap();
        db.collection::<OAuthState>(OAUTH_STATES)
            .insert_one(live_oauth_state(&user_id, &provider_id))
            .await
            .unwrap();

        reconcile_pending_oauth_placeholder(&db, &test_encryption_keys(), &user_id, &key_id)
            .await
            .unwrap();

        let key = get_key(&db, &key_id).await;
        assert_eq!(key.status, "pending_auth");
    }

    /// Active rows are terminal-success and must be left alone.
    #[tokio::test]
    async fn reconcile_noop_for_already_active_key() {
        let Some(db) = connect_test_database("user_api_key_reconcile_noop_active").await else {
            eprintln!("skipping user_api_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(provider_key(
                &key_id,
                &user_id,
                &provider_id,
                "active",
                "oauth2",
            ))
            .await
            .unwrap();

        reconcile_pending_oauth_placeholder(&db, &test_encryption_keys(), &user_id, &key_id)
            .await
            .unwrap();

        let key = get_key(&db, &key_id).await;
        assert_eq!(key.status, "active");
    }

    /// Issue #653 PR #723 review — Critical #1: in-flight OAuth callback
    /// race. After `handle_oauth_callback` atomically claims the OAuth
    /// state (`consumed: true`) but before the token-exchange roundtrip
    /// to the provider completes (~1+ s for Lark), reconcile must NOT
    /// see the in-progress flow as "abandoned". The state row is still
    /// present (with consumed=true and a live expires_at), so Pass 2's
    /// "no live state" check should treat it as live.
    #[tokio::test]
    async fn reconcile_keeps_pending_when_oauth_state_is_consumed_but_not_yet_deleted() {
        let Some(db) = connect_test_database("user_api_key_reconcile_in_flight_callback").await
        else {
            eprintln!("skipping user_api_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(provider_key(
                &key_id,
                &user_id,
                &provider_id,
                "pending_auth",
                "oauth2",
            ))
            .await
            .unwrap();
        // Simulate a callback that has atomically claimed the state but
        // hasn't yet finished the token exchange + insert. The row is
        // alive (not yet deleted by the cleanup at the end of
        // `handle_oauth_callback`) and within `expires_at`.
        let mut in_flight = live_oauth_state(&user_id, &provider_id);
        in_flight.consumed = true;
        db.collection::<OAuthState>(OAUTH_STATES)
            .insert_one(in_flight)
            .await
            .unwrap();

        reconcile_pending_oauth_placeholder(&db, &test_encryption_keys(), &user_id, &key_id)
            .await
            .unwrap();

        let key = get_key(&db, &key_id).await;
        assert_eq!(
            key.status, "pending_auth",
            "in-flight callback (consumed state, no token yet) must not be reported as abandoned"
        );
    }

    /// Issue #653 PR #723 review — Critical #2: org-scoped wizard flows.
    /// `OAuthState.user_id` is the actor (admin); the org user_id lives
    /// in `target_user_id`. The placeholder is owned by the org user.
    /// Reconcile must match the live state via `target_user_id` so that
    /// org-scoped placeholders aren't immediately failed on the first
    /// poll.
    #[tokio::test]
    async fn reconcile_finds_live_state_for_org_scoped_placeholder() {
        let Some(db) = connect_test_database("user_api_key_reconcile_org_scope_state_lookup").await
        else {
            eprintln!("skipping user_api_key_service integration test: no local MongoDB available");
            return;
        };

        let admin_id = uuid::Uuid::new_v4().to_string();
        let org_user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();

        // Placeholder lives under the org user id (the row owner).
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(provider_key(
                &key_id,
                &org_user_id,
                &provider_id,
                "pending_auth",
                "oauth2",
            ))
            .await
            .unwrap();
        // OAuth state is initiated by the admin actor on behalf of the
        // org — admin id in `user_id`, org id in `target_user_id`.
        db.collection::<OAuthState>(OAUTH_STATES)
            .insert_one(live_oauth_state_for_org(
                &admin_id,
                &org_user_id,
                &provider_id,
            ))
            .await
            .unwrap();

        // Reconcile is invoked with the row owner (the org user id).
        reconcile_pending_oauth_placeholder(&db, &test_encryption_keys(), &org_user_id, &key_id)
            .await
            .unwrap();

        let key = get_key(&db, &key_id).await;
        assert_eq!(
            key.status, "pending_auth",
            "org-scoped placeholder must not be failed when an OAuth state exists under an admin actor with target_user_id matching the row owner"
        );
    }

    /// Direct-credential keys (no provider_config_id) aren't OAuth-flow rows;
    /// they shouldn't be touched even when status happens to be pending_auth.
    #[tokio::test]
    async fn reconcile_noop_for_key_without_provider_config_id() {
        let Some(db) = connect_test_database("user_api_key_reconcile_noop_non_oauth").await else {
            eprintln!("skipping user_api_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();

        let mut key = sample_key("api_key");
        key.id = key_id.clone();
        key.user_id = user_id.clone();
        key.provider_config_id = None;
        key.status = "pending_auth".to_string();
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(key)
            .await
            .unwrap();

        reconcile_pending_oauth_placeholder(&db, &test_encryption_keys(), &user_id, &key_id)
            .await
            .unwrap();

        let key = get_key(&db, &key_id).await;
        assert_eq!(key.status, "pending_auth");
    }

    #[tokio::test]
    async fn fail_pending_placeholders_for_provider_scopes_by_provider() {
        let Some(db) = connect_test_database("user_api_key_fail_provider_scopes").await else {
            eprintln!("skipping user_api_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let other_provider_id = uuid::Uuid::new_v4().to_string();
        let matching_key = uuid::Uuid::new_v4().to_string();
        let other_key = uuid::Uuid::new_v4().to_string();

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_many(vec![
                provider_key(
                    &matching_key,
                    &user_id,
                    &provider_id,
                    "pending_auth",
                    "oauth2",
                ),
                provider_key(
                    &other_key,
                    &user_id,
                    &other_provider_id,
                    "pending_auth",
                    "oauth2",
                ),
            ])
            .await
            .unwrap();

        let failed =
            fail_pending_placeholders_for_provider(&db, &user_id, &provider_id, "access_denied")
                .await
                .unwrap();

        assert_eq!(failed, 1);
        assert_eq!(get_key(&db, &matching_key).await.status, "failed");
        assert_eq!(get_key(&db, &other_key).await.status, "pending_auth");
    }

    #[tokio::test]
    async fn write_oauth_tokens_to_key_activates_pending_key() {
        let Some(db) = connect_test_database("user_api_key_write_oauth_basic").await else {
            eprintln!("skipping write_oauth_tokens_to_key test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();

        let now = Utc::now();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let connection_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(UserApiKey {
                secret_context_versions: Default::default(),
                oauth_app_observation: None,
                credential_source: None,
                id: key_id.clone(),
                user_id: user_id.clone(),
                label: "Multi-conn Codex".to_string(),
                credential_type: "oauth2".to_string(),
                credential_encrypted: None,
                access_token_encrypted: None,
                refresh_token_encrypted: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: Some(provider_id.clone()),
                connection_id: Some(connection_id.clone()),
                oauth_attempt_nonce: None,
                user_oauth_client_id_encrypted: None,
                user_oauth_client_secret_encrypted: None,
                status: "pending_auth".to_string(),
                last_used_at: None,
                last_authorized_at: None,
                error_message: None,
                source: Some("user_created".to_string()),
                source_id: None,
                created_at: now,
                updated_at: now,
                credential_epoch: 1,
            })
            .await
            .unwrap();

        let expires = now + Duration::seconds(3600);
        write_oauth_tokens_to_key(
            &db,
            &encryption_keys,
            &connection_id,
            "access-token-123",
            Some("refresh-token-456"),
            Some("openid profile"),
            Some(expires),
            None,
        )
        .await
        .unwrap();

        let restored = get_key(&db, &key_id).await;
        assert_eq!(restored.status, "active");
        assert_eq!(restored.credential_type, "oauth2");
        assert!(restored.access_token_encrypted.is_some());
        assert!(restored.refresh_token_encrypted.is_some());
        assert_eq!(restored.token_scopes.as_deref(), Some("openid profile"));
        assert!(restored.expires_at.is_some());
        assert!(restored.error_message.is_none());
        // NyxID#917: fresh OAuth writes must stamp `last_authorized_at` —
        // the wizard's manage-scopes completion predicate polls for this to
        // advance, so dropping it silently would hang every re-auth flow.
        assert!(
            restored.last_authorized_at.is_some(),
            "fresh OAuth writes must stamp last_authorized_at for manage-scopes polling"
        );

        // Decrypt and verify the stored access token is the plaintext we wrote.
        let access_bytes =
            crate::services::credential_record_service::CredentialRecord::key(&restored)
                .decrypt(
                    &encryption_keys,
                    "access_token_encrypted",
                    restored.access_token_encrypted.as_ref().unwrap(),
                )
                .await
                .unwrap()
                .to_vec();
        assert_eq!(String::from_utf8(access_bytes).unwrap(), "access-token-123");
    }

    #[tokio::test]
    async fn sync_provider_token_skips_multi_connection_keys() {
        // B2 isolation test: a legacy `user_provider_tokens` refresh
        // sync must NOT touch any UserApiKey that carries its own
        // connection_id. Otherwise a legacy refresh on connection-null
        // keys would silently overwrite a multi-connection sibling's
        // independent token (the silent-alias bug reborn).
        let Some(db) = connect_test_database("user_api_key_sync_skips_multi_conn").await else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };

        crate::test_utils::init_test_audit_chain_hmac_key();
        let now = Utc::now();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let legacy_key_id = uuid::Uuid::new_v4().to_string();
        let multi_conn_key_id = uuid::Uuid::new_v4().to_string();
        let connection_id = uuid::Uuid::new_v4().to_string();

        // Legacy key: connection_id=None, pending_auth.
        let mut legacy = provider_key(
            &legacy_key_id,
            &user_id,
            &provider_id,
            "pending_auth",
            "oauth2",
        );
        legacy.access_token_encrypted = None;
        // Multi-connection key: connection_id=Some, also pending_auth.
        let mut multi = provider_key(
            &multi_conn_key_id,
            &user_id,
            &provider_id,
            "pending_auth",
            "oauth2",
        );
        multi.connection_id = Some(connection_id);
        multi.access_token_encrypted = None;

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_many(vec![legacy, multi])
            .await
            .unwrap();

        // Insert a legacy provider token to sync from.
        let token_id = uuid::Uuid::new_v4().to_string();
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(UserProviderToken {
                secret_context_versions: Default::default(),
                id: token_id.clone(),
                user_id: user_id.clone(),
                provider_config_id: provider_id.clone(),
                connection_id: None,
                credential_user_id: None,
                token_type: "oauth2".to_string(),
                access_token_encrypted: Some(
                    fixtures::token(
                        &token_id,
                        &user_id,
                        "access_token_encrypted",
                        b"legacy-access",
                    )
                    .await,
                ),
                refresh_token_encrypted: Some(
                    fixtures::token(
                        &token_id,
                        &user_id,
                        "refresh_token_encrypted",
                        b"fixture-refresh",
                    )
                    .await,
                ),
                token_scopes: Some("legacy".to_string()),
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
            })
            .await
            .unwrap();

        sync_provider_token_to_api_keys(&db, &test_encryption_keys(), &user_id, &provider_id)
            .await
            .unwrap();

        // Legacy key: tokens copied in, flipped to active.
        let legacy_after = get_key(&db, &legacy_key_id).await;
        assert_eq!(legacy_after.status, "active");
        assert_key_secret(&legacy_after, "access_token_encrypted", b"legacy-access").await;

        // Multi-connection key: completely untouched.
        let multi_after = get_key(&db, &multi_conn_key_id).await;
        assert_eq!(
            multi_after.status, "pending_auth",
            "multi-connection key must not be activated by a legacy sync"
        );
        assert!(
            multi_after.access_token_encrypted.is_none(),
            "multi-connection key must not inherit legacy tokens"
        );
    }

    #[tokio::test]
    async fn reconcile_skips_pass1_for_multi_connection_keys() {
        // B1 isolation: scenario from the design doc.
        //   1. Legacy codex A exists with a `user_provider_tokens` row.
        //   2. User adds codex B (multi-connection, pending_auth).
        //   3. A's background refresh bumps user_provider_tokens.updated_at
        //      past B's updated_at.
        //   4. GET /keys/{B.id} triggers reconcile on B. WITHOUT the fix,
        //      Pass 1 finds the newer token and activates B with A's
        //      credentials — the silent-alias bug.
        // With the fix, Pass 1 is skipped for multi-connection keys. Pass 2
        // still runs, but here B's own OAuthState is live, so the
        // placeholder is correctly left `pending_auth` for its own callback.
        let Some(db) = connect_test_database("user_api_key_reconcile_skips_pass1_multi").await
        else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };

        let now = Utc::now();
        let earlier = now - Duration::minutes(10);
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let multi_key_id = uuid::Uuid::new_v4().to_string();
        let conn_id = uuid::Uuid::new_v4().to_string();

        // Pending multi-connection placeholder created BEFORE the
        // legacy token's refresh bumped its updated_at.
        let mut multi = provider_key(
            &multi_key_id,
            &user_id,
            &provider_id,
            "pending_auth",
            "oauth2",
        );
        multi.connection_id = Some(conn_id.clone());
        multi.access_token_encrypted = None;
        multi.refresh_token_encrypted = None;
        multi.updated_at = earlier;
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(multi)
            .await
            .unwrap();

        // Legacy provider-token row, with a FRESHER updated_at — this is
        // the Pass 1 trap the reconcile logic must NOT take.
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(UserProviderToken {
                secret_context_versions: Default::default(),
                id: uuid::Uuid::new_v4().to_string(),
                user_id: user_id.clone(),
                provider_config_id: provider_id.clone(),
                connection_id: None,
                credential_user_id: None,
                token_type: "oauth2".to_string(),
                access_token_encrypted: Some(vec![9, 9, 9]),
                refresh_token_encrypted: Some(vec![8, 8, 8]),
                token_scopes: Some("legacy".to_string()),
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
                created_at: earlier,
                updated_at: now,
            })
            .await
            .unwrap();

        // B's own OAuthState is live (carries the matching connection_id)
        // so Pass 2 must NOT fail it — the flow is still in progress.
        let mut state = live_oauth_state(&user_id, &provider_id);
        state.connection_id = Some(conn_id.clone());
        db.collection::<OAuthState>(OAUTH_STATES)
            .insert_one(state)
            .await
            .unwrap();

        reconcile_pending_oauth_placeholder(&db, &test_encryption_keys(), &user_id, &multi_key_id)
            .await
            .unwrap();

        let after = get_key(&db, &multi_key_id).await;
        assert_eq!(
            after.status, "pending_auth",
            "multi-connection placeholder must stay pending: Pass 1 skipped, Pass 2 sees live state"
        );
        assert!(
            after.access_token_encrypted.is_none(),
            "multi-connection placeholder must not inherit legacy access_token"
        );
    }

    #[tokio::test]
    async fn reconcile_fails_abandoned_multi_connection_placeholder() {
        // Abandonment sweep: a multi-connection placeholder whose own
        // OAuthState is gone (user closed the provider tab, TTL swept the
        // state) must be marked `failed` by Pass 2 — same cleanup
        // guarantee legacy keys have. Without Pass 2 running for
        // multi-connection keys, the row would be a permanent orphan.
        let Some(db) = connect_test_database("user_api_key_reconcile_fails_abandoned_multi").await
        else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let multi_key_id = uuid::Uuid::new_v4().to_string();
        let conn_id = uuid::Uuid::new_v4().to_string();

        let mut multi = provider_key(
            &multi_key_id,
            &user_id,
            &provider_id,
            "pending_auth",
            "oauth2",
        );
        multi.connection_id = Some(conn_id.clone());
        multi.access_token_encrypted = None;
        // Age the placeholder past the 60s fresh-placeholder grace window
        // so Pass 2's abandonment sweep actually fires. A freshly-minted
        // multi-connection placeholder is deliberately spared (its
        // OAuthState insert is a beat behind `POST /keys`).
        multi.created_at = Utc::now() - Duration::minutes(5);
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(multi)
            .await
            .unwrap();

        // A live OAuthState exists for the SAME (user, provider) but a
        // DIFFERENT connection_id — a sibling connection's in-flight
        // flow. It must NOT keep this placeholder alive: Pass 2 is
        // scoped by connection_id.
        let mut sibling_state = live_oauth_state(&user_id, &provider_id);
        sibling_state.connection_id = Some(uuid::Uuid::new_v4().to_string());
        db.collection::<OAuthState>(OAUTH_STATES)
            .insert_one(sibling_state)
            .await
            .unwrap();

        reconcile_pending_oauth_placeholder(&db, &test_encryption_keys(), &user_id, &multi_key_id)
            .await
            .unwrap();

        let after = get_key(&db, &multi_key_id).await;
        assert_eq!(
            after.status, "failed",
            "abandoned multi-connection placeholder must be swept to failed by Pass 2"
        );
        assert!(
            after.error_message.is_some(),
            "failed placeholder should carry a user-facing error message"
        );
    }

    #[tokio::test]
    async fn reconcile_spares_fresh_multi_connection_placeholder_without_state() {
        // Race-window guard: between `POST /keys` (mints the multi-
        // connection placeholder) and the wizard's separate
        // OAuth-initiate request (creates the connection-scoped
        // OAuthState), a `GET /keys/:id` poll sees a placeholder with NO
        // matching live state. Pass 2 must NOT fail it — the state
        // insert is a beat behind. A placeholder younger than the 60s
        // grace window is spared.
        let Some(db) = connect_test_database("user_api_key_reconcile_spares_fresh_multi").await
        else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let multi_key_id = uuid::Uuid::new_v4().to_string();
        let conn_id = uuid::Uuid::new_v4().to_string();

        // Fresh placeholder: `provider_key` sets created_at = now, which
        // is well within the 60s grace window.
        let mut multi = provider_key(
            &multi_key_id,
            &user_id,
            &provider_id,
            "pending_auth",
            "oauth2",
        );
        multi.connection_id = Some(conn_id);
        multi.access_token_encrypted = None;
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(multi)
            .await
            .unwrap();

        // No OAuthState at all — simulating the gap before the
        // OAuth-initiate request lands.
        reconcile_pending_oauth_placeholder(&db, &test_encryption_keys(), &user_id, &multi_key_id)
            .await
            .unwrap();

        let after = get_key(&db, &multi_key_id).await;
        assert_eq!(
            after.status, "pending_auth",
            "a fresh multi-connection placeholder must be spared by the grace window"
        );
    }

    #[tokio::test]
    async fn fail_pending_placeholders_skips_multi_connection_keys() {
        // B2 isolation test for the failure path: a legacy provider
        // denial must NOT mark a concurrent multi-connection placeholder
        // as failed. Otherwise an unrelated codex / Lark add could be
        // sabotaged by a sibling's bad refresh.
        let Some(db) = connect_test_database("user_api_key_fail_skips_multi_conn").await else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let legacy_key_id = uuid::Uuid::new_v4().to_string();
        let multi_key_id = uuid::Uuid::new_v4().to_string();
        let conn_id = uuid::Uuid::new_v4().to_string();

        let legacy = provider_key(
            &legacy_key_id,
            &user_id,
            &provider_id,
            "pending_auth",
            "oauth2",
        );
        let mut multi = provider_key(
            &multi_key_id,
            &user_id,
            &provider_id,
            "pending_auth",
            "oauth2",
        );
        multi.connection_id = Some(conn_id);

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_many(vec![legacy, multi])
            .await
            .unwrap();

        let failed =
            fail_pending_placeholders_for_provider(&db, &user_id, &provider_id, "access_denied")
                .await
                .unwrap();

        assert_eq!(failed, 1, "only the legacy key should be failed");
        assert_eq!(get_key(&db, &legacy_key_id).await.status, "failed");
        assert_eq!(
            get_key(&db, &multi_key_id).await.status,
            "pending_auth",
            "multi-connection key must not be failed by a legacy denial"
        );
    }

    #[tokio::test]
    async fn fail_connection_placeholder_marks_matching_placeholder_failed() {
        let Some(db) = connect_test_database("user_api_key_fail_conn_marks_matching").await else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();
        let conn_id = uuid::Uuid::new_v4().to_string();

        let mut key = provider_key(&key_id, &user_id, &provider_id, "pending_auth", "oauth2");
        key.connection_id = Some(conn_id.clone());
        key.credential_encrypted = Some(vec![1, 2]);
        key.access_token_encrypted = Some(vec![3, 4]);
        key.refresh_token_encrypted = Some(vec![5, 6]);
        key.token_scopes = Some("scope1".to_string());
        key.expires_at = Some(Utc::now());

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(key)
            .await
            .unwrap();

        let modified = fail_connection_placeholder(&db, &conn_id, "test_error_message")
            .await
            .unwrap();

        assert_eq!(modified, 1);

        let updated = get_key(&db, &key_id).await;
        assert_eq!(updated.status, "failed");
        assert_eq!(
            updated.error_message,
            Some("test_error_message".to_string())
        );
        assert!(updated.credential_encrypted.is_none());
        assert!(updated.access_token_encrypted.is_none());
        assert!(updated.refresh_token_encrypted.is_none());
        assert!(updated.token_scopes.is_none());
        assert!(updated.expires_at.is_none());
    }

    #[tokio::test]
    async fn fail_connection_placeholder_isolation() {
        let Some(db) = connect_test_database("user_api_key_fail_conn_isolation").await else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let key_x_id = uuid::Uuid::new_v4().to_string();
        let key_y_id = uuid::Uuid::new_v4().to_string();
        let conn_x = uuid::Uuid::new_v4().to_string();
        let conn_y = uuid::Uuid::new_v4().to_string();

        let mut key_x = provider_key(&key_x_id, &user_id, &provider_id, "pending_auth", "oauth2");
        key_x.connection_id = Some(conn_x.clone());

        let mut key_y = provider_key(&key_y_id, &user_id, &provider_id, "pending_auth", "oauth2");
        key_y.connection_id = Some(conn_y.clone());

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_many(vec![key_x, key_y])
            .await
            .unwrap();

        let modified = fail_connection_placeholder(&db, &conn_x, "error_x")
            .await
            .unwrap();

        assert_eq!(modified, 1);

        assert_eq!(get_key(&db, &key_x_id).await.status, "failed");
        assert_eq!(get_key(&db, &key_y_id).await.status, "pending_auth");
    }

    #[tokio::test]
    async fn fail_connection_placeholder_race_safety() {
        let Some(db) = connect_test_database("user_api_key_fail_conn_race").await else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();
        let conn_id = uuid::Uuid::new_v4().to_string();

        let mut key = provider_key(&key_id, &user_id, &provider_id, "active", "oauth2");
        key.connection_id = Some(conn_id.clone());

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(key)
            .await
            .unwrap();

        let modified = fail_connection_placeholder(&db, &conn_id, "late_error")
            .await
            .unwrap();

        assert_eq!(modified, 0);

        let updated = get_key(&db, &key_id).await;
        assert_eq!(updated.status, "active");
        assert!(updated.error_message.is_none());
    }

    #[tokio::test]
    async fn write_oauth_tokens_to_key_treats_empty_refresh_as_absent() {
        let Some(db) = connect_test_database("user_api_key_write_oauth_empty_refresh").await else {
            eprintln!("skipping write_oauth_tokens_to_key test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let now = Utc::now();
        let connection_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(UserApiKey {
                secret_context_versions: Default::default(),
                oauth_app_observation: None,
                credential_source: None,
                id: key_id.clone(),
                user_id: uuid::Uuid::new_v4().to_string(),
                label: "k".to_string(),
                credential_type: "oauth2".to_string(),
                credential_encrypted: None,
                access_token_encrypted: None,
                refresh_token_encrypted: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: Some(uuid::Uuid::new_v4().to_string()),
                connection_id: Some(connection_id.clone()),
                oauth_attempt_nonce: None,
                user_oauth_client_id_encrypted: None,
                user_oauth_client_secret_encrypted: None,
                status: "pending_auth".to_string(),
                last_used_at: None,
                last_authorized_at: None,
                error_message: None,
                source: Some("user_created".to_string()),
                source_id: None,
                created_at: now,
                updated_at: now,
                credential_epoch: 1,
            })
            .await
            .unwrap();

        // Empty-string refresh should serialize as Null (same as None),
        // not encrypt and store an empty ciphertext blob. Also test that
        // `token_scopes: None` round-trips as None.
        write_oauth_tokens_to_key(
            &db,
            &encryption_keys,
            &connection_id,
            "access-token",
            Some(""),
            None,
            None,
            None,
        )
        .await
        .unwrap();

        let restored = get_key(&db, &key_id).await;
        assert_eq!(restored.status, "active");
        assert!(restored.refresh_token_encrypted.is_none());
        assert!(restored.token_scopes.is_none());
    }

    #[tokio::test]
    async fn write_oauth_tokens_to_key_preserves_existing_refresh_and_scopes_on_reauth() {
        // NyxID#917: manage-scopes re-auth often exchanges a code that returns
        // a new access_token but omits `refresh_token` (issued once at initial
        // grant) and/or `scope` (optional in OAuth token responses). The write
        // must preserve the previously-stored values rather than overwriting
        // them with Null, otherwise the wizard reports success while the
        // connection silently loses refresh capability or its recorded grant.
        let Some(db) = connect_test_database("user_api_key_write_oauth_preserves_reauth").await
        else {
            eprintln!("skipping write_oauth_tokens_to_key test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();

        let now = Utc::now();
        let connection_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();
        let owner = uuid::Uuid::new_v4().to_string();
        let existing_refresh = fixtures::key(
            &key_id,
            &owner,
            "refresh_token_encrypted",
            b"existing-refresh-token",
        )
        .await;

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(UserApiKey {
                secret_context_versions: Default::default(),
                oauth_app_observation: None,
                credential_source: None,
                id: key_id.clone(),
                user_id: owner.clone(),
                label: "preserve-on-reauth".to_string(),
                credential_type: "oauth2".to_string(),
                credential_encrypted: None,
                access_token_encrypted: Some(
                    fixtures::key(
                        &key_id,
                        &owner,
                        "access_token_encrypted",
                        b"previous-access-token",
                    )
                    .await,
                ),
                refresh_token_encrypted: Some(existing_refresh.clone()),
                token_scopes: Some("openid profile email".to_string()),
                expires_at: None,
                provider_config_id: Some(uuid::Uuid::new_v4().to_string()),
                connection_id: Some(connection_id.clone()),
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
            })
            .await
            .unwrap();

        // Re-auth: provider returned a new access_token but omitted both
        // `refresh_token` and `scope`. Existing values must survive.
        write_oauth_tokens_to_key(
            &db,
            &encryption_keys,
            &connection_id,
            "new-access-token",
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();

        let restored = get_key(&db, &key_id).await;
        assert_eq!(restored.status, "active");
        // Access token rotated to the new value.
        let access_bytes =
            crate::services::credential_record_service::CredentialRecord::key(&restored)
                .decrypt(
                    &encryption_keys,
                    "access_token_encrypted",
                    restored.access_token_encrypted.as_ref().unwrap(),
                )
                .await
                .unwrap()
                .to_vec();
        assert_eq!(String::from_utf8(access_bytes).unwrap(), "new-access-token");
        // Refresh token preserved (provider didn't return one).
        assert_eq!(
            restored.refresh_token_encrypted.as_deref(),
            Some(existing_refresh.as_slice()),
            "refresh_token_encrypted must survive when provider omits refresh_token on re-auth"
        );
        assert_eq!(
            crate::services::credential_record_service::CredentialRecord::key(&restored)
                .decrypt(
                    &encryption_keys,
                    "refresh_token_encrypted",
                    restored.refresh_token_encrypted.as_deref().unwrap()
                )
                .await
                .unwrap()
                .as_slice(),
            b"existing-refresh-token"
        );
        assert!(
            !restored
                .secret_context_versions
                .contains_key("refresh_token_encrypted"),
            "preserving a legacy refresh ciphertext must retain its absent marker"
        );
        // Scopes preserved (provider didn't return `scope`).
        assert_eq!(
            restored.token_scopes.as_deref(),
            Some("openid profile email"),
            "token_scopes must survive when provider omits scope on re-auth"
        );
        // Fresh-auth stamp advances even when scopes/refresh don't change —
        // this is the completion signal the wizard polls for.
        assert!(restored.last_authorized_at.is_some());
    }

    #[tokio::test]
    async fn sync_after_authorization_stamps_last_authorized_at_on_legacy_keys() {
        // NyxID#917: the fresh-auth wrapper must stamp `last_authorized_at`
        // on legacy (`connection_id: null`) UserApiKey rows when fanning out
        // a freshly-minted UserProviderToken. The wizard's manage-scopes
        // completion predicate polls for this stamp to advance — without it,
        // every legacy re-auth times out at 5 minutes.
        let Some(db) = connect_test_database("user_api_key_sync_after_auth_stamps").await else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };

        let now = Utc::now();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();

        // Legacy key (connection_id=None) that has previously been
        // authorized at some point. last_authorized_at starts None — the
        // wizard captures this value before initiating re-auth and waits
        // for it to advance.
        let mut legacy = provider_key(&key_id, &user_id, &provider_id, "active", "oauth2");
        legacy.last_authorized_at = None;
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(legacy)
            .await
            .unwrap();

        let token_id = uuid::Uuid::new_v4().to_string();
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(UserProviderToken {
                secret_context_versions: Default::default(),
                id: token_id.clone(),
                user_id: user_id.clone(),
                provider_config_id: provider_id.clone(),
                connection_id: None,
                credential_user_id: None,
                token_type: "oauth2".to_string(),
                access_token_encrypted: Some(
                    fixtures::token(
                        &token_id,
                        &user_id,
                        "access_token_encrypted",
                        b"fixture-access",
                    )
                    .await,
                ),
                refresh_token_encrypted: Some(
                    fixtures::token(
                        &token_id,
                        &user_id,
                        "refresh_token_encrypted",
                        b"fixture-refresh",
                    )
                    .await,
                ),
                token_scopes: Some("read".to_string()),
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
            })
            .await
            .unwrap();

        sync_provider_token_to_api_keys_after_authorization(
            &db,
            &test_encryption_keys(),
            &user_id,
            &provider_id,
        )
        .await
        .unwrap();

        let after = get_key(&db, &key_id).await;
        assert!(
            after.last_authorized_at.is_some(),
            "fresh-auth wrapper must stamp last_authorized_at so the wizard's manage-scopes poller exits instead of timing out"
        );
        assert_eq!(
            after.credential_epoch, 2,
            "fresh legacy OAuth authorization must invalidate pending approvals"
        );
        // Sanity: the token did fan out too.
        assert_key_secret(&after, "access_token_encrypted", b"fixture-access").await;
    }

    #[tokio::test]
    async fn sync_without_authorization_does_not_stamp_last_authorized_at() {
        // NyxID#917 (codex review #4 risk): the non-stamping wrapper must
        // NOT advance `last_authorized_at`, otherwise the wizard's
        // manage-scopes poller would false-complete on a background
        // refresh / disconnect / proxy-time sync the user didn't initiate.
        let Some(db) = connect_test_database("user_api_key_sync_no_stamp").await else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };

        crate::test_utils::init_test_audit_chain_hmac_key();
        let now = Utc::now();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();

        let mut legacy = provider_key(&key_id, &user_id, &provider_id, "active", "oauth2");
        legacy.last_authorized_at = None;
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(legacy)
            .await
            .unwrap();

        let token_id = uuid::Uuid::new_v4().to_string();
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(UserProviderToken {
                secret_context_versions: Default::default(),
                id: token_id.clone(),
                user_id: user_id.clone(),
                provider_config_id: provider_id.clone(),
                connection_id: None,
                credential_user_id: None,
                token_type: "oauth2".to_string(),
                access_token_encrypted: Some(
                    fixtures::token(
                        &token_id,
                        &user_id,
                        "access_token_encrypted",
                        b"refresh-access",
                    )
                    .await,
                ),
                refresh_token_encrypted: Some(
                    fixtures::token(
                        &token_id,
                        &user_id,
                        "refresh_token_encrypted",
                        b"fixture-refresh",
                    )
                    .await,
                ),
                token_scopes: Some("read".to_string()),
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
            })
            .await
            .unwrap();

        // Plain (non-stamping) sync — used by refresh / manual disconnect /
        // proxy-time refresh paths.
        sync_provider_token_to_api_keys(&db, &test_encryption_keys(), &user_id, &provider_id)
            .await
            .unwrap();

        let after = get_key(&db, &key_id).await;
        // Token still fans out…
        assert_key_secret(&after, "access_token_encrypted", b"refresh-access").await;
        // …but `last_authorized_at` stays None — only the fresh-auth
        // wrapper advances it, so a background refresh can't accidentally
        // satisfy the wizard's manage-scopes completion predicate.
        assert!(
            after.last_authorized_at.is_none(),
            "non-stamping wrapper must leave last_authorized_at untouched"
        );
    }

    #[tokio::test]
    async fn write_oauth_tokens_to_key_returns_not_found_for_unknown_connection() {
        let Some(db) = connect_test_database("user_api_key_write_oauth_not_found").await else {
            eprintln!("skipping write_oauth_tokens_to_key test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();

        let bogus_connection_id = uuid::Uuid::new_v4().to_string();
        let result = write_oauth_tokens_to_key(
            &db,
            &encryption_keys,
            &bogus_connection_id,
            "access-token",
            None,
            None,
            None,
            None,
        )
        .await;

        match result {
            Err(crate::errors::AppError::NotFound(_)) => {}
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn write_oauth_tokens_to_key_refuses_to_resurrect_revoked_key() {
        // A duplicate or late provider callback for a connection the user
        // has since revoked must NOT flip the key back to `active`.
        // `revoked` / `failed` are terminal — same contract as
        // `sync_provider_token_to_api_keys`.
        let Some(db) = connect_test_database("user_api_key_write_oauth_revoked").await else {
            eprintln!("skipping write_oauth_tokens_to_key test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();

        let now = Utc::now();
        let connection_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(UserApiKey {
                secret_context_versions: Default::default(),
                oauth_app_observation: None,
                credential_source: None,
                id: key_id.clone(),
                user_id: uuid::Uuid::new_v4().to_string(),
                label: "revoked codex".to_string(),
                credential_type: "oauth2".to_string(),
                credential_encrypted: None,
                access_token_encrypted: None,
                refresh_token_encrypted: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: Some(uuid::Uuid::new_v4().to_string()),
                connection_id: Some(connection_id.clone()),
                oauth_attempt_nonce: None,
                user_oauth_client_id_encrypted: None,
                user_oauth_client_secret_encrypted: None,
                status: "revoked".to_string(),
                last_used_at: None,
                last_authorized_at: None,
                error_message: None,
                source: Some("user_created".to_string()),
                source_id: None,
                created_at: now,
                updated_at: now,
                credential_epoch: 1,
            })
            .await
            .unwrap();

        let result = write_oauth_tokens_to_key(
            &db,
            &encryption_keys,
            &connection_id,
            "access-token",
            None,
            None,
            None,
            None,
        )
        .await;

        // The terminal-status filter means no row matches → NotFound.
        match result {
            Err(crate::errors::AppError::NotFound(_)) => {}
            other => panic!("expected NotFound for revoked key, got {other:?}"),
        }

        // The revoked key is untouched — not resurrected to `active`.
        let after = get_key(&db, &key_id).await;
        assert_eq!(after.status, "revoked");
        assert!(after.access_token_encrypted.is_none());
    }

    #[tokio::test]
    async fn write_oauth_tokens_to_key_only_touches_matching_connection() {
        let Some(db) = connect_test_database("user_api_key_write_oauth_isolated").await else {
            eprintln!("skipping write_oauth_tokens_to_key test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();

        let now = Utc::now();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let conn_a = uuid::Uuid::new_v4().to_string();
        let conn_b = uuid::Uuid::new_v4().to_string();
        let key_a = uuid::Uuid::new_v4().to_string();
        let key_b = uuid::Uuid::new_v4().to_string();

        // Insert two pending keys for the same user+provider but different
        // connection_ids — this is the multi-add scenario (e.g. user adds
        // a second codex; both keys exist concurrently while one is
        // authorizing).
        for (key_id, conn_id) in [(&key_a, &conn_a), (&key_b, &conn_b)] {
            db.collection::<UserApiKey>(super::COLLECTION_NAME)
                .insert_one(UserApiKey {
                    secret_context_versions: Default::default(),
                    oauth_app_observation: None,
                    credential_source: None,
                    id: key_id.clone(),
                    user_id: user_id.clone(),
                    label: format!("Key for {conn_id}"),
                    credential_type: "oauth2".to_string(),
                    credential_encrypted: None,
                    access_token_encrypted: None,
                    refresh_token_encrypted: None,
                    token_scopes: None,
                    expires_at: None,
                    provider_config_id: Some(provider_id.clone()),
                    connection_id: Some(conn_id.clone()),
                    oauth_attempt_nonce: None,
                    user_oauth_client_id_encrypted: None,
                    user_oauth_client_secret_encrypted: None,
                    status: "pending_auth".to_string(),
                    last_used_at: None,
                    last_authorized_at: None,
                    error_message: None,
                    source: Some("user_created".to_string()),
                    source_id: None,
                    created_at: now,
                    updated_at: now,
                    credential_epoch: 1,
                })
                .await
                .unwrap();
        }

        // Authorize only connection A.
        write_oauth_tokens_to_key(
            &db,
            &encryption_keys,
            &conn_a,
            "token-for-A",
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();

        let restored_a = get_key(&db, &key_a).await;
        let restored_b = get_key(&db, &key_b).await;

        assert_eq!(restored_a.status, "active");
        assert!(restored_a.access_token_encrypted.is_some());

        // Connection B must be untouched — proves the new write path
        // does NOT fan out across a `(user, provider)` pair.
        assert_eq!(restored_b.status, "pending_auth");
        assert!(restored_b.access_token_encrypted.is_none());
    }

    // ──────────────────────────────────────────────────────────────────
    // BYO Custom App credentials (Lark / Feishu / Twitter multi-connection).
    // These prove that `create_api_key` actually persists the user-
    // provided OAuth client_id/secret onto the new `UserApiKey`, which
    // `refresh_user_api_key_in_place` already knows how to read.
    // Without this write path, multi-connection Lark refresh fails on
    // first expiry.
    // ──────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn create_api_key_stores_byo_oauth_client_credentials() {
        let Some(db) = connect_test_database("user_api_key_create_with_byo_creds").await else {
            eprintln!("skipping create_api_key BYO test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let connection_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &encryption_keys,
            &user_id,
            super::CreateApiKeyParams {
                label: "Marketing Lark",
                credential_type: "oauth2",
                credential: "",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: Some(&provider_id),
                connection_id: Some(&connection_id),
                oauth_client_id: Some("cli_marketing_app"),
                oauth_client_secret: Some("super-secret-marketing"),
                status: "pending_auth",
                source: Some("user_created"),
                source_id: None,
            },
        )
        .await
        .unwrap();

        let stored = get_key(&db, &key.id).await;
        assert_eq!(
            stored.connection_id.as_deref(),
            Some(connection_id.as_str())
        );
        let enc_cid = stored
            .user_oauth_client_id_encrypted
            .as_ref()
            .expect("client_id must be persisted");
        let enc_sec = stored
            .user_oauth_client_secret_encrypted
            .as_ref()
            .expect("client_secret must be persisted");
        let dec_cid = crate::services::credential_record_service::CredentialRecord::key(&stored)
            .decrypt(&encryption_keys, "user_oauth_client_id_encrypted", enc_cid)
            .await
            .unwrap()
            .to_vec();
        let dec_sec = crate::services::credential_record_service::CredentialRecord::key(&stored)
            .decrypt(
                &encryption_keys,
                "user_oauth_client_secret_encrypted",
                enc_sec,
            )
            .await
            .unwrap()
            .to_vec();
        assert_eq!(String::from_utf8(dec_cid).unwrap(), "cli_marketing_app");
        assert_eq!(
            String::from_utf8(dec_sec).unwrap(),
            "super-secret-marketing"
        );
    }

    #[tokio::test]
    async fn create_api_key_rejects_unpaired_byo_credentials() {
        let Some(db) = connect_test_database("user_api_key_create_unpaired_byo").await else {
            eprintln!("skipping unpaired-BYO test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        // Only client_id supplied — missing secret half.
        let err = super::create_api_key(
            &db,
            &encryption_keys,
            &user_id,
            super::CreateApiKeyParams {
                label: "Bad",
                credential_type: "oauth2",
                credential: "",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: None,
                oauth_client_id: Some("cli_orphan"),
                oauth_client_secret: None,
                status: "pending_auth",
                source: Some("user_created"),
                source_id: None,
            },
        )
        .await
        .expect_err("unpaired BYO should be rejected");
        assert!(matches!(err, crate::errors::AppError::ValidationError(_)));
    }

    // ── Pure function tests (no MongoDB) ──────────────────────────

    #[test]
    fn provider_token_type_to_api_key_type_maps_api_key() {
        assert_eq!(
            super::provider_token_type_to_api_key_type("api_key").unwrap(),
            "api_key"
        );
    }

    #[test]
    fn provider_token_type_to_api_key_type_maps_oauth2() {
        assert_eq!(
            super::provider_token_type_to_api_key_type("oauth2").unwrap(),
            "oauth2"
        );
    }

    #[test]
    fn provider_token_type_to_api_key_type_rejects_unknown() {
        let err = super::provider_token_type_to_api_key_type("bearer")
            .expect_err("unknown token type should fail");
        assert!(matches!(err, crate::errors::AppError::Internal(ref m) if m.contains("bearer")));
    }

    #[test]
    fn provider_token_type_to_api_key_type_rejects_empty() {
        let err = super::provider_token_type_to_api_key_type("")
            .expect_err("empty token type should fail");
        assert!(matches!(err, crate::errors::AppError::Internal(_)));
    }

    #[test]
    fn normalize_error_message_trims_whitespace() {
        assert_eq!(
            super::normalize_error_message("  access denied  "),
            "access denied"
        );
    }

    #[test]
    fn normalize_error_message_defaults_when_empty() {
        assert_eq!(
            super::normalize_error_message(""),
            "OAuth authorization failed"
        );
    }

    #[test]
    fn normalize_error_message_defaults_when_whitespace_only() {
        assert_eq!(
            super::normalize_error_message("   \t\n  "),
            "OAuth authorization failed"
        );
    }

    #[test]
    fn normalize_error_message_truncates_long_messages() {
        let long_message = "x".repeat(1000);
        let result = super::normalize_error_message(&long_message);
        assert_eq!(result.len(), super::MAX_ERROR_MESSAGE_LENGTH);
        assert!(result.chars().all(|c| c == 'x'));
    }

    #[test]
    fn normalize_error_message_preserves_at_boundary() {
        let exact = "y".repeat(super::MAX_ERROR_MESSAGE_LENGTH);
        assert_eq!(super::normalize_error_message(&exact), exact);
    }

    #[test]
    fn optional_binary_bson_some_returns_binary() {
        let data = vec![1u8, 2, 3];
        let result = super::optional_binary_bson(Some(&data));
        match result {
            bson::Bson::Binary(b) => {
                assert_eq!(b.bytes, vec![1, 2, 3]);
                assert_eq!(b.subtype, bson::spec::BinarySubtype::Generic);
            }
            other => panic!("expected Binary, got {other:?}"),
        }
    }

    #[test]
    fn optional_binary_bson_none_returns_null() {
        assert_eq!(super::optional_binary_bson(None), bson::Bson::Null);
    }

    #[test]
    fn optional_binary_bson_empty_vec_returns_binary() {
        let data = vec![];
        let result = super::optional_binary_bson(Some(&data));
        match result {
            bson::Bson::Binary(b) => assert!(b.bytes.is_empty()),
            other => panic!("expected Binary with empty bytes, got {other:?}"),
        }
    }

    #[test]
    fn optional_string_bson_some_returns_string() {
        let result = super::optional_string_bson(Some("hello"));
        assert_eq!(result, bson::Bson::String("hello".to_string()));
    }

    #[test]
    fn optional_string_bson_none_returns_null() {
        assert_eq!(super::optional_string_bson(None), bson::Bson::Null);
    }

    #[test]
    fn optional_string_bson_empty_string_returns_string() {
        let result = super::optional_string_bson(Some(""));
        assert_eq!(result, bson::Bson::String(String::new()));
    }

    #[test]
    fn optional_datetime_bson_some_returns_datetime() {
        let dt = Utc::now();
        let result = super::optional_datetime_bson(Some(dt));
        match result {
            bson::Bson::DateTime(_) => {}
            other => panic!("expected DateTime, got {other:?}"),
        }
    }

    #[test]
    fn optional_datetime_bson_none_returns_null() {
        assert_eq!(super::optional_datetime_bson(None), bson::Bson::Null);
    }

    #[test]
    fn has_server_credential_api_key_with_cred() {
        let mut key = sample_key("api_key");
        key.credential_encrypted = Some(vec![42]);
        assert!(has_server_credential(&key));
    }

    #[test]
    fn has_server_credential_api_key_without_cred() {
        let key = sample_key("api_key");
        assert!(!has_server_credential(&key));
    }

    #[test]
    fn has_server_credential_basic_with_cred() {
        let mut key = sample_key("basic");
        key.credential_encrypted = Some(vec![1, 2]);
        assert!(has_server_credential(&key));
    }

    #[test]
    fn has_server_credential_oauth2_empty_access_token() {
        let mut key = sample_key("oauth2");
        key.access_token_encrypted = Some(vec![]);
        assert!(!has_server_credential(&key));
    }

    #[tokio::test]
    async fn create_api_key_omits_byo_when_none_supplied() {
        // Regression guard: existing call sites that don't supply BYO
        // creds must continue to store `None` for both encrypted halves,
        // so legacy keys aren't accidentally tagged as BYO.
        let Some(db) = connect_test_database("user_api_key_create_no_byo").await else {
            eprintln!("skipping no-BYO test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &encryption_keys,
            &user_id,
            super::CreateApiKeyParams {
                label: "Plain API key",
                credential_type: "api_key",
                credential: "sk-test-123",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "active",
                source: Some("user_created"),
                source_id: None,
            },
        )
        .await
        .unwrap();

        let stored = get_key(&db, &key.id).await;
        assert!(stored.user_oauth_client_id_encrypted.is_none());
        assert!(stored.user_oauth_client_secret_encrypted.is_none());
    }

    // ──────────────────────────────────────────────────────────────────
    // New integration tests for uncovered CRUD and lifecycle functions.
    // ──────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn list_api_keys_returns_multiple_sorted_by_created_at_desc() {
        let Some(db) = connect_test_database("user_api_key_svc_list_multi").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key1 = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "First",
                credential_type: "api_key",
                credential: "s1",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        let key2 = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Second",
                credential_type: "bearer",
                credential: "s2",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        let keys = super::list_api_keys(&db, &user_id).await.unwrap();
        assert_eq!(keys.len(), 2);
        // Most recent first (sorted by created_at desc).
        assert_eq!(keys[0].id, key2.id);
        assert_eq!(keys[1].id, key1.id);
    }

    #[tokio::test]
    async fn list_api_keys_isolates_by_user() {
        let Some(db) = connect_test_database("user_api_key_svc_list_isolate").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_a = uuid::Uuid::new_v4().to_string();
        let user_b = uuid::Uuid::new_v4().to_string();

        super::create_api_key(
            &db,
            &enc,
            &user_a,
            super::CreateApiKeyParams {
                label: "A's key",
                credential_type: "api_key",
                credential: "sa",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        super::create_api_key(
            &db,
            &enc,
            &user_b,
            super::CreateApiKeyParams {
                label: "B's key",
                credential_type: "api_key",
                credential: "sb",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        let a_keys = super::list_api_keys(&db, &user_a).await.unwrap();
        let b_keys = super::list_api_keys(&db, &user_b).await.unwrap();
        assert_eq!(a_keys.len(), 1);
        assert_eq!(a_keys[0].label, "A's key");
        assert_eq!(b_keys.len(), 1);
        assert_eq!(b_keys[0].label, "B's key");
    }

    #[tokio::test]
    async fn create_api_key_oauth2_stores_access_token_from_credential() {
        let Some(db) = connect_test_database("user_api_key_svc_oauth2_create").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "OAuth Token",
                credential_type: "oauth2",
                credential: "access-token-value",
                access_token: None,
                refresh_token: Some("refresh-val"),
                token_scopes: Some("openid profile"),
                expires_at: Some(Utc::now() + Duration::hours(1)),
                provider_config_id: Some("prov-1"),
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

        assert_eq!(key.credential_type, "oauth2");
        // For OAuth2, credential is stored as access_token, not credential_encrypted.
        assert!(key.credential_encrypted.is_none());
        assert!(key.access_token_encrypted.is_some());
        assert!(key.refresh_token_encrypted.is_some());
        assert_eq!(key.token_scopes.as_deref(), Some("openid profile"));
        assert!(key.expires_at.is_some());

        // Verify round-trip via decryption.
        let access_bytes = crate::services::credential_record_service::CredentialRecord::key(&key)
            .decrypt(
                &enc,
                "access_token_encrypted",
                key.access_token_encrypted.as_ref().unwrap(),
            )
            .await
            .unwrap()
            .to_vec();
        assert_eq!(
            String::from_utf8(access_bytes).unwrap(),
            "access-token-value"
        );
    }

    #[tokio::test]
    async fn create_api_key_oauth2_explicit_access_token_overrides_credential() {
        let Some(db) = connect_test_database("user_api_key_svc_oauth2_explicit_at").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "OAuth Explicit",
                credential_type: "oauth2",
                credential: "should-be-ignored-for-credential-encrypted",
                access_token: Some("explicit-access"),
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        assert!(key.credential_encrypted.is_none());
        let access_bytes = crate::services::credential_record_service::CredentialRecord::key(&key)
            .decrypt(
                &enc,
                "access_token_encrypted",
                key.access_token_encrypted.as_ref().unwrap(),
            )
            .await
            .unwrap()
            .to_vec();
        assert_eq!(String::from_utf8(access_bytes).unwrap(), "explicit-access");
    }

    #[tokio::test]
    async fn create_api_key_label_too_long_rejected() {
        let Some(db) = connect_test_database("user_api_key_svc_label_too_long").await else {
            return;
        };
        let enc = test_encryption_keys();
        let long_label = "a".repeat(201);
        let err = super::create_api_key(
            &db,
            &enc,
            "user-1",
            super::CreateApiKeyParams {
                label: &long_label,
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "active",
                source: None,
                source_id: None,
            },
        )
        .await
        .expect_err("label >200 chars should fail");
        assert!(matches!(err, crate::errors::AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn create_api_key_credential_too_long_rejected() {
        let Some(db) = connect_test_database("user_api_key_svc_cred_too_long").await else {
            return;
        };
        let enc = test_encryption_keys();
        let long_cred = "x".repeat(8193);
        let err = super::create_api_key(
            &db,
            &enc,
            "user-1",
            super::CreateApiKeyParams {
                label: "Test",
                credential_type: "api_key",
                credential: &long_cred,
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "active",
                source: None,
                source_id: None,
            },
        )
        .await
        .expect_err("credential >8192 bytes should fail");
        assert!(matches!(err, crate::errors::AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn create_api_key_from_provider_token_creates_key() {
        let Some(db) = connect_test_database("user_api_key_svc_from_prov_token").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let token = provider_token(&user_id, &provider_id).await;

        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(&token)
            .await
            .unwrap();
        let key = super::create_api_key_from_provider_token(
            &db,
            &crate::test_utils::test_encryption_keys(),
            &user_id,
            "GitHub OAuth",
            &provider_id,
            &token,
        )
        .await
        .unwrap();

        assert_eq!(key.user_id, user_id);
        assert_eq!(key.label, "GitHub OAuth");
        assert_eq!(key.credential_type, "oauth2");
        assert_eq!(
            key.provider_config_id.as_deref(),
            Some(provider_id.as_str())
        );
        assert_eq!(key.status, "active");
        assert_eq!(key.source.as_deref(), Some("user_created"));
        assert_eq!(key.source_id.as_deref(), Some(token.id.as_str()));
        assert_key_secret(&key, "access_token_encrypted", b"fixture-access").await;
        assert_key_secret(&key, "refresh_token_encrypted", b"fixture-refresh").await;

        // Verify stored in DB.
        let fetched = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(fetched.label, "GitHub OAuth");
    }

    #[tokio::test]
    async fn create_api_key_from_provider_token_deduplicates() {
        let Some(db) = connect_test_database("user_api_key_svc_from_prov_dedup").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let token = provider_token(&user_id, &provider_id).await;

        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(&token)
            .await
            .unwrap();
        let key1 = super::create_api_key_from_provider_token(
            &db,
            &crate::test_utils::test_encryption_keys(),
            &user_id,
            "First Call",
            &provider_id,
            &token,
        )
        .await
        .unwrap();

        let key2 = super::create_api_key_from_provider_token(
            &db,
            &crate::test_utils::test_encryption_keys(),
            &user_id,
            "Second Call",
            &provider_id,
            &token,
        )
        .await
        .unwrap();

        // Should return the same key (deduplication by source+source_id).
        assert_eq!(key1.id, key2.id);
        assert_eq!(key2.label, "First Call");
    }

    #[tokio::test]
    async fn sync_provider_token_does_not_duplicate_source_identity_across_legacy_keys() {
        let (db, token) = provider_copy_fixture().await;
        let keys = test_encryption_keys();
        let owner = &token.user_id;
        let provider = &token.provider_config_id;
        let first = provider_key("first", owner, provider, "active", "oauth2");
        let second = provider_key("second", owner, provider, "active", "oauth2");
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_many([first, second])
            .await
            .unwrap();

        super::sync_refreshed_provider_token_to_api_keys(&db, &keys, owner, provider)
            .await
            .expect("refresh must update both legacy keys");
        for id in ["first", "second"] {
            let key = get_key(&db, id).await;
            assert_eq!(key.status, "active");
            assert!(key.source_id.is_none());
            assert_eq!(key.credential_epoch, 1);
            assert!(key.last_authorized_at.is_none());
            assert_key_secret(&key, "access_token_encrypted", b"fixture-access").await;
        }

        sync_provider_token_to_api_keys_after_authorization(&db, &keys, owner, provider)
            .await
            .unwrap();
        for id in ["first", "second"] {
            let key = get_key(&db, id).await;
            assert!(key.source_id.is_none());
            assert_eq!(key.credential_epoch, 2);
            assert!(key.last_authorized_at.is_some());
        }
    }

    #[tokio::test]
    async fn proxy_and_mcp_refresh_preserve_revoked_provider_copy() {
        use crate::models::{user, user_endpoint, user_service};
        use crate::mw::rate_limit::PlatformUserRateLimitPolicy;
        use crate::services::{node_ws_manager::NodeWsManager, proxy_service};
        use crate::test_utils::{test_user, test_user_endpoint, test_user_service};

        let (db, token) = provider_copy_fixture().await;
        let owner = &token.user_id;
        let provider = &token.provider_config_id;
        let keys = test_encryption_keys();
        db.collection::<user::User>(user::COLLECTION_NAME)
            .insert_one(test_user(owner, user::UserType::Person))
            .await
            .unwrap();
        let mut revoked = provider_key("old", owner, provider, "revoked", "oauth2");
        revoked.source_id = Some(token.id.clone());
        let live = provider_key("live", owner, provider, "active", "oauth2");
        let credentials = db.collection::<UserApiKey>(super::COLLECTION_NAME);
        credentials.insert_many([revoked, live]).await.unwrap();
        let endpoint = test_user_endpoint(
            "endpoint",
            owner,
            "Service",
            "https://service.example.test",
            None,
            None,
        );
        let mut service = test_user_service("service", owner, "example", &endpoint.id, None, None);
        service.api_key_id = Some("live".into());
        service.auth_method = "bearer".into();
        service.auth_key_name = "Authorization".into();
        db.collection::<user_endpoint::UserEndpoint>(user_endpoint::COLLECTION_NAME)
            .insert_one(endpoint)
            .await
            .unwrap();
        db.collection::<user_service::UserService>(user_service::COLLECTION_NAME)
            .insert_one(&service)
            .await
            .unwrap();

        let context = proxy_service::ProxyExecutionContext::new(
            None,
            PlatformUserRateLimitPolicy::disabled(),
        );
        let nodes = std::sync::Arc::new(NodeWsManager::new(30, 100));
        let by_slug = proxy_service::resolve_proxy_target_from_user_service(
            &db,
            &keys,
            &nodes,
            owner,
            Some(&service.slug),
            None,
            context,
        )
        .await
        .unwrap()
        .unwrap();
        // Force the next request through lazy refresh again.
        credentials
            .update_one(
                doc! {"_id":"live"},
                doc! {"$set":{"expires_at":bson::DateTime::now()}},
            )
            .await
            .unwrap();
        let by_id = proxy_service::resolve_proxy_target_by_user_service_id(
            &db,
            &keys,
            owner,
            &service.id,
            Some(&service.slug),
            None,
            context,
        )
        .await
        .unwrap()
        .unwrap();
        for resolution in [by_slug, by_id] {
            assert_eq!(resolution.api_key_id.as_deref(), Some("live"));
            assert_eq!(resolution.target.credential.as_str(), "fixture-access");
        }
        let old = get_key(&db, "old").await;
        assert_eq!(old.status, "revoked");
        assert_eq!(old.source_id, Some(token.id));
        assert!(old.access_token_encrypted.is_none());
        assert!(get_key(&db, "live").await.expires_at.is_none());
    }

    #[tokio::test]
    async fn create_provider_copy_scopes_source_identity_to_destination_owner() {
        let (db, token) = provider_copy_fixture().await;
        let destination = Uuid::new_v4().to_string();
        let original = copy_token(&db, &token, &token.user_id).await.unwrap();
        let copy = copy_token(&db, &token, &destination).await.unwrap();
        assert_eq!(original.user_id, token.user_id);
        assert_eq!(original.source_id.as_ref(), Some(&token.id));
        assert_eq!(copy.user_id, destination);
        assert_ne!(original.id, copy.id);
        assert_ne!(original.source_id, copy.source_id);
        assert_key_secret(&copy, "access_token_encrypted", b"fixture-access").await;
        let reused = copy_token(&db, &token, &destination).await.unwrap();
        assert_eq!(reused.id, copy.id);
    }

    #[tokio::test]
    async fn provider_copy_retries_when_another_owner_holds_the_legacy_id() {
        let (db, token) = provider_copy_fixture().await;
        let destination = Uuid::new_v4().to_string();
        let mut legacy = provider_key(
            "legacy",
            &destination,
            &token.provider_config_id,
            "expired",
            "oauth2",
        );
        legacy.source_id = Some(token.id.clone());
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(&legacy)
            .await
            .unwrap();

        let personal = copy_token(&db, &token, &token.user_id).await.unwrap();
        assert_eq!(personal.user_id, token.user_id);
        assert_ne!(personal.id, legacy.id);
        assert_eq!(
            personal.source_id,
            Some(format!("{}:{}", token.id, token.user_id))
        );
        let reused = copy_token(&db, &token, &token.user_id).await.unwrap();
        assert_eq!(reused.id, personal.id);
        let existing = copy_token(&db, &token, &destination).await.unwrap();
        assert_eq!(existing.id, legacy.id);
        assert_eq!(existing.status, "expired");
        assert_eq!(existing.user_id, destination);
    }

    #[tokio::test]
    async fn concurrent_provider_copy_first_use_reuses_committed_key() {
        let (db, token) = provider_copy_fixture().await;
        let (first, second) = tokio::join!(
            copy_token(&db, &token, &token.user_id),
            copy_token(&db, &token, &token.user_id),
        );
        assert_eq!(first.unwrap().id, second.unwrap().id);
        assert_eq!(
            db.collection::<UserApiKey>(super::COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn revoked_copy_is_reused_and_deleted_copy_can_be_recreated() {
        let (db, token) = provider_copy_fixture().await;
        let first = copy_token(&db, &token, &token.user_id).await.unwrap();
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .update_one(
                doc! { "_id": &first.id },
                doc! { "$set": { "status": "revoked" } },
            )
            .await
            .unwrap();
        let revoked = copy_token(&db, &token, &token.user_id).await.unwrap();
        assert_eq!(revoked.id, first.id);
        assert_eq!(revoked.status, "revoked");

        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .delete_one(doc! { "_id": &first.id })
            .await
            .unwrap();
        let recreated = copy_token(&db, &token, &token.user_id).await.unwrap();
        assert_ne!(recreated.id, first.id);
        assert_eq!(recreated.source_id.as_deref(), Some(token.id.as_str()));
    }

    #[tokio::test]
    async fn create_api_key_from_provider_token_rejects_empty_label() {
        let Some(db) = connect_test_database("user_api_key_svc_from_prov_empty_label").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let token = provider_token(&user_id, &provider_id).await;

        let err = super::create_api_key_from_provider_token(
            &db,
            &crate::test_utils::test_encryption_keys(),
            &user_id,
            "",
            &provider_id,
            &token,
        )
        .await
        .expect_err("empty label should fail");
        assert!(matches!(err, crate::errors::AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn create_api_key_from_provider_token_api_key_type() {
        let Some(db) = connect_test_database("user_api_key_svc_from_prov_apikey").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let mut token = provider_token(&user_id, &provider_id).await;
        token.token_type = "api_key".to_string();
        token.api_key_encrypted = Some(
            fixtures::token(
                &token.id,
                &token.user_id,
                "api_key_encrypted",
                b"fixture-api-key",
            )
            .await,
        );
        token.access_token_encrypted = None;
        token.refresh_token_encrypted = None;

        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(&token)
            .await
            .unwrap();
        let key = super::create_api_key_from_provider_token(
            &db,
            &crate::test_utils::test_encryption_keys(),
            &user_id,
            "API Key Provider",
            &provider_id,
            &token,
        )
        .await
        .unwrap();

        assert_eq!(key.credential_type, "api_key");
        assert_key_secret(&key, "credential_encrypted", b"fixture-api-key").await;
    }

    #[tokio::test]
    async fn update_api_key_rotates_credential_for_api_key_type() {
        let Some(db) = connect_test_database("user_api_key_svc_update_cred").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Rotatable",
                credential_type: "api_key",
                credential: "old-secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        super::update_api_key(&db, &enc, &user_id, &key.id, None, Some("new-secret"))
            .await
            .unwrap();

        let updated = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(updated.status, "active");
        let cred_bytes =
            crate::services::credential_record_service::CredentialRecord::key(&updated)
                .decrypt(
                    &enc,
                    "credential_encrypted",
                    updated.credential_encrypted.as_ref().unwrap(),
                )
                .await
                .unwrap()
                .to_vec();
        assert_eq!(String::from_utf8(cred_bytes).unwrap(), "new-secret");
        assert_eq!(updated.credential_epoch, 2);
    }

    #[tokio::test]
    async fn update_api_key_rotates_credential_for_oauth2_type() {
        let Some(db) = connect_test_database("user_api_key_svc_update_cred_oauth").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "OAuth Rotatable",
                credential_type: "oauth2",
                credential: "old-access",
                access_token: None,
                refresh_token: Some("old-refresh"),
                token_scopes: Some("scope1"),
                expires_at: None,
                provider_config_id: None,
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

        super::update_api_key(&db, &enc, &user_id, &key.id, None, Some("new-access-token"))
            .await
            .unwrap();

        let updated = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        // For oauth2, credential rotation stores in access_token_encrypted
        // and nullifies refresh_token, expires_at, token_scopes.
        assert!(updated.credential_encrypted.is_none());
        let access_bytes =
            crate::services::credential_record_service::CredentialRecord::key(&updated)
                .decrypt(
                    &enc,
                    "access_token_encrypted",
                    updated.access_token_encrypted.as_ref().unwrap(),
                )
                .await
                .unwrap()
                .to_vec();
        assert_eq!(String::from_utf8(access_bytes).unwrap(), "new-access-token");
        assert!(updated.refresh_token_encrypted.is_none());
        assert!(updated.expires_at.is_none());
        assert!(updated.token_scopes.is_none());
        assert_eq!(updated.status, "active");
    }

    #[tokio::test]
    async fn update_api_key_rejects_empty_credential() {
        let Some(db) = connect_test_database("user_api_key_svc_update_empty_cred").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "key",
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        let err = super::update_api_key(&db, &enc, &user_id, &key.id, None, Some(""))
            .await
            .expect_err("empty credential should fail");
        assert!(matches!(err, crate::errors::AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn update_api_key_rejects_too_long_credential() {
        let Some(db) = connect_test_database("user_api_key_svc_update_long_cred").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "key",
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        let long_cred = "x".repeat(8193);
        let err = super::update_api_key(&db, &enc, &user_id, &key.id, None, Some(&long_cred))
            .await
            .expect_err("credential >8192 should fail");
        assert!(matches!(err, crate::errors::AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn update_api_key_rejects_empty_label() {
        let Some(db) = connect_test_database("user_api_key_svc_update_empty_label").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "orig",
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        let err = super::update_api_key(&db, &enc, &user_id, &key.id, Some(""), None)
            .await
            .expect_err("empty label should fail");
        assert!(matches!(err, crate::errors::AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn update_api_key_rejects_node_managed_credential_rotation() {
        let Some(db) = connect_test_database("user_api_key_svc_update_node_managed").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Node Key",
                credential_type: "node_managed",
                credential: "",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        let err = super::update_api_key(&db, &enc, &user_id, &key.id, None, Some("new-cred"))
            .await
            .expect_err("node_managed should reject credential rotation");
        assert!(matches!(err, crate::errors::AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn update_api_key_not_found_for_wrong_user() {
        let Some(db) = connect_test_database("user_api_key_svc_update_wrong_user").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "key",
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        let err = super::update_api_key(&db, &enc, "wrong-user", &key.id, Some("New Label"), None)
            .await
            .expect_err("wrong user should 404");
        assert!(matches!(err, crate::errors::AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn delete_api_key_blocked_by_active_service_reference() {
        let Some(db) = connect_test_database("user_api_key_svc_delete_conflict").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Referenced",
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        // Insert a UserService that references this api_key_id.
        let mut svc = crate::test_utils::test_user_service(
            &uuid::Uuid::new_v4().to_string(),
            &user_id,
            "test-svc",
            &uuid::Uuid::new_v4().to_string(),
            None,
            None,
        );
        svc.api_key_id = Some(key.id.clone());
        svc.is_active = true;
        db.collection::<crate::models::user_service::UserService>(super::USER_SERVICES)
            .insert_one(&svc)
            .await
            .unwrap();

        let err = super::delete_api_key(&db, &user_id, &key.id)
            .await
            .expect_err("should conflict when service references key");
        assert!(matches!(err, crate::errors::AppError::Conflict(_)));

        // Key should still exist.
        let still_exists = super::get_api_key(&db, &user_id, &key.id).await;
        assert!(still_exists.is_ok());
    }

    #[tokio::test]
    async fn delete_api_key_wrong_user_returns_not_found() {
        let Some(db) = connect_test_database("user_api_key_svc_delete_wrong_user").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "key",
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        let err = super::delete_api_key(&db, "wrong-user", &key.id)
            .await
            .expect_err("wrong user should 404");
        assert!(matches!(err, crate::errors::AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn delete_api_key_nonexistent_returns_not_found() {
        let Some(db) = connect_test_database("user_api_key_svc_delete_nonexist").await else {
            return;
        };
        let err = super::delete_api_key(&db, "user-1", "nonexistent-key-id")
            .await
            .expect_err("nonexistent key should 404");
        assert!(matches!(err, crate::errors::AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn touch_last_used_preserves_edit_timestamp() {
        let Some(db) = connect_test_database("user_api_key_svc_touch").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Touchable",
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        // Compare persisted timestamps: BSON stores milliseconds, while the
        // value returned by create_api_key can retain submillisecond precision.
        let before = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert!(before.last_used_at.is_none());

        super::touch_last_used(&db, &key.id).await;

        let updated = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert!(updated.last_used_at.unwrap() >= before.created_at);
        assert_eq!(updated.updated_at, before.updated_at);
    }

    #[tokio::test]
    async fn revoke_api_key_if_pending_revokes_pending_auth_key() {
        let Some(db) = connect_test_database("user_api_key_svc_revoke_pending").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Pending Key",
                credential_type: "oauth2",
                credential: "",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: Some("prov-1"),
                connection_id: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "pending_auth",
                source: None,
                source_id: None,
            },
        )
        .await
        .unwrap();

        let revoked = super::revoke_api_key_if_pending(&db, &user_id, &key.id)
            .await
            .unwrap();
        assert!(revoked, "pending_auth key should be revoked");

        let after = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(after.status, "revoked");
        // Provider link cleared as defense-in-depth.
        assert!(after.provider_config_id.is_none());
        assert!(after.credential_encrypted.is_none());
        assert!(after.access_token_encrypted.is_none());
        assert!(after.refresh_token_encrypted.is_none());
    }

    #[tokio::test]
    async fn revoke_api_key_if_pending_returns_false_for_active_key() {
        let Some(db) = connect_test_database("user_api_key_svc_revoke_active").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Active Key",
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        let revoked = super::revoke_api_key_if_pending(&db, &user_id, &key.id)
            .await
            .unwrap();
        assert!(!revoked, "active key should NOT be revoked");

        let after = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(after.status, "active");
    }

    #[tokio::test]
    async fn revoke_api_key_if_pending_not_found_for_nonexistent_key() {
        let Some(db) = connect_test_database("user_api_key_svc_revoke_notfound").await else {
            return;
        };
        let err = super::revoke_api_key_if_pending(&db, "user-1", "no-such-key")
            .await
            .expect_err("nonexistent key should 404");
        assert!(matches!(err, crate::errors::AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn revoke_api_key_if_pending_not_found_for_wrong_user() {
        let Some(db) = connect_test_database("user_api_key_svc_revoke_wrong_user").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "key",
                credential_type: "oauth2",
                credential: "",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "pending_auth",
                source: None,
                source_id: None,
            },
        )
        .await
        .unwrap();

        let err = super::revoke_api_key_if_pending(&db, "wrong-user", &key.id)
            .await
            .expect_err("wrong user should 404");
        assert!(matches!(err, crate::errors::AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn activate_node_managed_api_key_sets_status_active() {
        let Some(db) = connect_test_database("user_api_key_svc_activate_node").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Node Key",
                credential_type: "api_key",
                credential: "temp",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "pending_auth",
                source: None,
                source_id: None,
            },
        )
        .await
        .unwrap();

        super::activate_node_managed_api_key(&db, &user_id, &key.id)
            .await
            .unwrap();

        let after = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(after.status, "active");
        assert_eq!(after.credential_type, "node_managed");
        // Credentials are cleared by the reset.
        assert!(after.credential_encrypted.is_none());
        assert!(after.access_token_encrypted.is_none());
        assert!(after.refresh_token_encrypted.is_none());
    }

    #[tokio::test]
    async fn activate_node_managed_not_found_for_missing_key() {
        let Some(db) = connect_test_database("user_api_key_svc_activate_node_nf").await else {
            return;
        };
        let err = super::activate_node_managed_api_key(&db, "user-1", "no-such-key")
            .await
            .expect_err("missing key should 404");
        assert!(matches!(err, crate::errors::AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn mark_provider_connection_pending_resets_to_pending_auth() {
        let Some(db) = connect_test_database("user_api_key_svc_mark_pending").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Key",
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        super::mark_provider_connection_pending(&db, &user_id, &key.id, "oauth2")
            .await
            .unwrap();

        let after = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(after.status, "pending_auth");
        assert_eq!(after.credential_type, "oauth2");
        // All credential fields cleared.
        assert!(after.credential_encrypted.is_none());
        assert!(after.access_token_encrypted.is_none());
        assert!(after.refresh_token_encrypted.is_none());
        assert!(after.token_scopes.is_none());
        assert!(after.expires_at.is_none());
        assert!(after.error_message.is_none());
    }

    #[tokio::test]
    async fn mark_provider_connection_pending_not_found() {
        let Some(db) = connect_test_database("user_api_key_svc_mark_pending_nf").await else {
            return;
        };
        let err = super::mark_provider_connection_pending(&db, "user-1", "no-such-key", "oauth2")
            .await
            .expect_err("missing key should 404");
        assert!(matches!(err, crate::errors::AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn mark_provider_connection_pending_by_connection_id_retries_failed_key() {
        let Some(db) = connect_test_database("user_api_key_svc_retry_failed_connection").await
        else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let connection_id = uuid::Uuid::new_v4().to_string();
        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Failed connection",
                credential_type: "oauth2",
                credential: "",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: Some(connection_id.as_str()),
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "failed",
                source: None,
                source_id: None,
            },
        )
        .await
        .unwrap();

        super::mark_provider_connection_pending_by_connection_id(
            &db,
            &user_id,
            &connection_id,
            "oauth2",
        )
        .await
        .unwrap();

        let after = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(after.status, "pending_auth");
        assert!(after.error_message.is_none());
    }

    #[tokio::test]
    async fn mark_provider_connection_pending_by_connection_id_preserves_active_key() {
        let Some(db) = connect_test_database("user_api_key_svc_preserve_active_connection").await
        else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let connection_id = uuid::Uuid::new_v4().to_string();
        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Active connection",
                credential_type: "oauth2",
                credential: "",
                access_token: Some("access-token"),
                refresh_token: Some("refresh-token"),
                token_scopes: Some("repo"),
                expires_at: Some(Utc::now() + Duration::hours(1)),
                provider_config_id: None,
                connection_id: Some(connection_id.as_str()),
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "active",
                source: None,
                source_id: None,
            },
        )
        .await
        .unwrap();

        super::mark_provider_connection_pending_by_connection_id(
            &db,
            &user_id,
            &connection_id,
            "oauth2",
        )
        .await
        .unwrap();

        let after = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(after.status, "active");
        assert!(after.access_token_encrypted.is_some());
        assert!(after.refresh_token_encrypted.is_some());
        assert_eq!(after.token_scopes.as_deref(), Some("repo"));
    }

    #[tokio::test]
    async fn chat_attempt_generation_rejects_stale_success_and_failure() {
        let Some(db) = connect_test_database("chat_oauth_attempt_generation").await else {
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let connection_id = uuid::Uuid::new_v4().to_string();
        let key = super::create_api_key(
            &db,
            &encryption_keys,
            &user_id,
            super::CreateApiKeyParams {
                label: "Chat OAuth",
                credential_type: "oauth2",
                credential: "",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: Some(&provider_id),
                connection_id: Some(&connection_id),
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "pending_auth",
                source: None,
                source_id: None,
            },
        )
        .await
        .unwrap();
        let attempt_a = uuid::Uuid::new_v4().to_string();
        let attempt_b = uuid::Uuid::new_v4().to_string();
        super::begin_chat_oauth_attempt(&db, &user_id, &connection_id, &attempt_a)
            .await
            .unwrap();
        super::begin_chat_oauth_attempt(&db, &user_id, &connection_id, &attempt_b)
            .await
            .unwrap();

        assert_eq!(
            super::fail_chat_oauth_placeholder(&db, &connection_id, &attempt_a, "late denial")
                .await
                .unwrap(),
            0
        );
        assert!(
            !super::write_chat_oauth_tokens_to_key(
                &db,
                &encryption_keys,
                &connection_id,
                &attempt_a,
                "stale-token",
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap()
        );

        let pending = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(pending.status, "pending_auth");
        assert_eq!(
            pending.oauth_attempt_nonce.as_deref(),
            Some(attempt_b.as_str())
        );

        assert!(
            super::write_chat_oauth_tokens_to_key(
                &db,
                &encryption_keys,
                &connection_id,
                &attempt_b,
                "fresh-token",
                None,
                Some("read:user"),
                None,
                None,
            )
            .await
            .unwrap()
        );
        let active = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(active.status, "active");
        assert!(active.oauth_attempt_nonce.is_none());
        assert_eq!(
            super::fail_chat_oauth_placeholder(&db, &connection_id, &attempt_a, "late denial")
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn chat_attempt_preserves_active_credential_until_guarded_success() {
        let Some(db) = connect_test_database("chat_oauth_preserves_active").await else {
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let connection_id = uuid::Uuid::new_v4().to_string();
        let expires_at = Utc::now() + chrono::Duration::hours(1);
        let key = super::create_api_key(
            &db,
            &encryption_keys,
            &user_id,
            super::CreateApiKeyParams {
                label: "Active chat OAuth",
                credential_type: "oauth2",
                credential: "",
                access_token: Some("working-access"),
                refresh_token: Some("working-refresh"),
                token_scopes: Some("repo read:user"),
                expires_at: Some(expires_at),
                provider_config_id: Some(&provider_id),
                connection_id: Some(&connection_id),
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "active",
                source: None,
                source_id: None,
            },
        )
        .await
        .unwrap();
        let before = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        let attempt_a = uuid::Uuid::new_v4().to_string();

        super::begin_chat_oauth_attempt(&db, &user_id, &connection_id, &attempt_a)
            .await
            .unwrap();
        let initiated = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(initiated.status, "active");
        assert_eq!(
            initiated.access_token_encrypted,
            before.access_token_encrypted
        );
        assert_eq!(
            initiated.refresh_token_encrypted,
            before.refresh_token_encrypted
        );
        assert_eq!(initiated.token_scopes, before.token_scopes);
        assert_eq!(initiated.expires_at, before.expires_at);
        assert_eq!(
            initiated.oauth_attempt_nonce.as_deref(),
            Some(attempt_a.as_str())
        );

        assert_eq!(
            super::fail_chat_oauth_placeholder(
                &db,
                &connection_id,
                &attempt_a,
                "authorization denied",
            )
            .await
            .unwrap(),
            1
        );
        let denied = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(denied.status, "active");
        assert_eq!(denied.access_token_encrypted, before.access_token_encrypted);
        assert_eq!(
            denied.refresh_token_encrypted,
            before.refresh_token_encrypted
        );
        assert_eq!(denied.token_scopes, before.token_scopes);
        assert_eq!(denied.expires_at, before.expires_at);
        assert!(denied.oauth_attempt_nonce.is_none());

        let attempt_b = uuid::Uuid::new_v4().to_string();
        super::begin_chat_oauth_attempt(&db, &user_id, &connection_id, &attempt_b)
            .await
            .unwrap();
        assert!(
            super::write_chat_oauth_tokens_to_key(
                &db,
                &encryption_keys,
                &connection_id,
                &attempt_b,
                "replacement-access",
                Some("replacement-refresh"),
                Some("read:user"),
                None,
                None,
            )
            .await
            .unwrap()
        );
        let replaced = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(replaced.status, "active");
        assert_ne!(
            replaced.access_token_encrypted,
            before.access_token_encrypted
        );
        assert_ne!(
            replaced.refresh_token_encrypted,
            before.refresh_token_encrypted
        );
        assert_eq!(replaced.token_scopes.as_deref(), Some("read:user"));
        assert!(replaced.oauth_attempt_nonce.is_none());
    }

    #[tokio::test]
    async fn chat_attempt_resets_unhealthy_key_and_scopes_stamp_to_owner() {
        let Some(db) = connect_test_database("chat_oauth_unhealthy_owner_scope").await else {
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let connection_id = uuid::Uuid::new_v4().to_string();
        let key = super::create_api_key(
            &db,
            &encryption_keys,
            &user_id,
            super::CreateApiKeyParams {
                label: "Failed chat OAuth",
                credential_type: "oauth2",
                credential: "",
                access_token: Some("stale-access"),
                refresh_token: Some("stale-refresh"),
                token_scopes: Some("stale-scope"),
                expires_at: Some(Utc::now()),
                provider_config_id: Some(&provider_id),
                connection_id: Some(&connection_id),
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "failed",
                source: None,
                source_id: None,
            },
        )
        .await
        .unwrap();
        let attempt = uuid::Uuid::new_v4().to_string();

        let wrong_owner =
            super::begin_chat_oauth_attempt(&db, "different-owner", &connection_id, &attempt)
                .await
                .expect_err("a different owner must not stamp the key");
        assert!(matches!(wrong_owner, crate::errors::AppError::NotFound(_)));
        assert!(
            super::get_api_key(&db, &user_id, &key.id)
                .await
                .unwrap()
                .oauth_attempt_nonce
                .is_none()
        );

        super::begin_chat_oauth_attempt(&db, &user_id, &connection_id, &attempt)
            .await
            .unwrap();
        let reset = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(reset.status, "pending_auth");
        assert!(reset.access_token_encrypted.is_none());
        assert!(reset.refresh_token_encrypted.is_none());
        assert!(reset.token_scopes.is_none());
        assert!(reset.expires_at.is_none());
        assert_eq!(reset.oauth_attempt_nonce.as_deref(), Some(attempt.as_str()));
    }

    #[tokio::test]
    async fn legacy_oauth_mutations_invalidate_chat_generations() {
        let Some(db) = connect_test_database("legacy_oauth_invalidates_chat_generation").await
        else {
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let connection_id = uuid::Uuid::new_v4().to_string();
        let key = super::create_api_key(
            &db,
            &encryption_keys,
            &user_id,
            super::CreateApiKeyParams {
                label: "Cross-flow OAuth",
                credential_type: "oauth2",
                credential: "",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: Some(&provider_id),
                connection_id: Some(&connection_id),
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "pending_auth",
                source: None,
                source_id: None,
            },
        )
        .await
        .unwrap();

        let attempt_a = uuid::Uuid::new_v4().to_string();
        super::begin_chat_oauth_attempt(&db, &user_id, &connection_id, &attempt_a)
            .await
            .unwrap();
        super::mark_provider_connection_pending(&db, &user_id, &key.id, "oauth2")
            .await
            .unwrap();
        assert!(
            super::get_api_key(&db, &user_id, &key.id)
                .await
                .unwrap()
                .oauth_attempt_nonce
                .is_none()
        );
        assert!(
            !super::write_chat_oauth_tokens_to_key(
                &db,
                &encryption_keys,
                &connection_id,
                &attempt_a,
                "stale-after-reset",
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap()
        );

        let attempt_b = uuid::Uuid::new_v4().to_string();
        super::begin_chat_oauth_attempt(&db, &user_id, &connection_id, &attempt_b)
            .await
            .unwrap();
        super::write_oauth_tokens_to_key(
            &db,
            &encryption_keys,
            &connection_id,
            "legacy-success",
            None,
            Some("legacy-scope"),
            None,
            None,
        )
        .await
        .unwrap();
        assert!(
            super::get_api_key(&db, &user_id, &key.id)
                .await
                .unwrap()
                .oauth_attempt_nonce
                .is_none()
        );
        assert!(
            !super::write_chat_oauth_tokens_to_key(
                &db,
                &encryption_keys,
                &connection_id,
                &attempt_b,
                "stale-after-success",
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap()
        );

        super::mark_provider_connection_pending(&db, &user_id, &key.id, "oauth2")
            .await
            .unwrap();
        let attempt_c = uuid::Uuid::new_v4().to_string();
        super::begin_chat_oauth_attempt(&db, &user_id, &connection_id, &attempt_c)
            .await
            .unwrap();
        assert_eq!(
            super::fail_connection_placeholder(&db, &connection_id, "legacy failure")
                .await
                .unwrap(),
            1
        );
        let failed = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(failed.status, "failed");
        assert!(failed.oauth_attempt_nonce.is_none());
        assert_eq!(
            super::fail_chat_oauth_placeholder(&db, &connection_id, &attempt_c, "stale denial")
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn promote_node_managed_api_key_stores_credential() {
        let Some(db) = connect_test_database("user_api_key_svc_promote_node").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Node to Promote",
                credential_type: "node_managed",
                credential: "",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        super::promote_node_managed_api_key(&db, &enc, &user_id, &key.id, "api_key", "sk-new-key")
            .await
            .unwrap();

        let after = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(after.credential_type, "api_key");
        assert_eq!(after.status, "active");
        let cred_bytes = crate::services::credential_record_service::CredentialRecord::key(&after)
            .decrypt(
                &enc,
                "credential_encrypted",
                after.credential_encrypted.as_ref().unwrap(),
            )
            .await
            .unwrap()
            .to_vec();
        assert_eq!(String::from_utf8(cred_bytes).unwrap(), "sk-new-key");
    }

    #[tokio::test]
    async fn promote_node_managed_rejects_invalid_target_type() {
        let Some(db) = connect_test_database("user_api_key_svc_promote_bad_type").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Node",
                credential_type: "node_managed",
                credential: "",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        // Promote to "node_managed" itself should fail.
        let err = super::promote_node_managed_api_key(
            &db,
            &enc,
            &user_id,
            &key.id,
            "node_managed",
            "cred",
        )
        .await
        .expect_err("promoting to node_managed should fail");
        assert!(matches!(err, crate::errors::AppError::ValidationError(_)));

        // Invalid type.
        let err = super::promote_node_managed_api_key(
            &db,
            &enc,
            &user_id,
            &key.id,
            "unknown_type",
            "cred",
        )
        .await
        .expect_err("invalid type should fail");
        assert!(matches!(err, crate::errors::AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn promote_node_managed_rejects_empty_credential() {
        let Some(db) = connect_test_database("user_api_key_svc_promote_empty_cred").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Node",
                credential_type: "node_managed",
                credential: "",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        let err = super::promote_node_managed_api_key(&db, &enc, &user_id, &key.id, "api_key", "")
            .await
            .expect_err("empty credential should fail");
        assert!(matches!(err, crate::errors::AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn promote_node_managed_rejects_too_long_credential() {
        let Some(db) = connect_test_database("user_api_key_svc_promote_long_cred").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Node",
                credential_type: "node_managed",
                credential: "",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        let long_cred = "x".repeat(8193);
        let err = super::promote_node_managed_api_key(
            &db, &enc, &user_id, &key.id, "api_key", &long_cred,
        )
        .await
        .expect_err("credential >8192 should fail");
        assert!(matches!(err, crate::errors::AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn promote_node_managed_rejects_non_node_managed_key() {
        let Some(db) = connect_test_database("user_api_key_svc_promote_non_node").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Already API Key",
                credential_type: "api_key",
                credential: "existing",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        let err =
            super::promote_node_managed_api_key(&db, &enc, &user_id, &key.id, "bearer", "new-cred")
                .await
                .expect_err("promoting non-node_managed should fail");
        assert!(matches!(err, crate::errors::AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn promote_node_managed_rejects_provider_backed_key() {
        let Some(db) = connect_test_database("user_api_key_svc_promote_provider_backed").await
        else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Provider Node",
                credential_type: "node_managed",
                credential: "",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: Some("some-provider"),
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

        let err = super::promote_node_managed_api_key(
            &db, &enc, &user_id, &key.id, "api_key", "new-cred",
        )
        .await
        .expect_err("provider-backed node key should not be promotable");
        assert!(matches!(err, crate::errors::AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn fail_oauth_placeholders_routes_to_connection_placeholder() {
        let Some(db) = connect_test_database("user_api_key_svc_fail_oauth_conn").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();
        let conn_id = uuid::Uuid::new_v4().to_string();

        let mut key = provider_key(&key_id, &user_id, &provider_id, "pending_auth", "oauth2");
        key.connection_id = Some(conn_id.clone());
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(key)
            .await
            .unwrap();

        let failed = super::fail_oauth_placeholders(
            &db,
            &user_id,
            &provider_id,
            Some(&conn_id),
            "denied by user",
        )
        .await
        .unwrap();

        assert_eq!(failed, 1);
        assert_eq!(get_key(&db, &key_id).await.status, "failed");
    }

    #[tokio::test]
    async fn fail_oauth_placeholders_routes_to_legacy_when_no_connection_id() {
        let Some(db) = connect_test_database("user_api_key_svc_fail_oauth_legacy").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();

        let key = provider_key(&key_id, &user_id, &provider_id, "pending_auth", "oauth2");
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(key)
            .await
            .unwrap();

        let failed =
            super::fail_oauth_placeholders(&db, &user_id, &provider_id, None, "provider error")
                .await
                .unwrap();

        assert_eq!(failed, 1);
        assert_eq!(get_key(&db, &key_id).await.status, "failed");
    }

    #[tokio::test]
    async fn sync_provider_token_revokes_keys_when_no_provider_token() {
        let Some(db) = connect_test_database("user_api_key_svc_sync_revokes").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();

        let key = provider_key(&key_id, &user_id, &provider_id, "active", "oauth2");
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(key)
            .await
            .unwrap();

        // No UserProviderToken exists for this user+provider, so
        // sync_provider_token_to_api_keys should revoke all matching keys.
        sync_provider_token_to_api_keys(&db, &test_encryption_keys(), &user_id, &provider_id)
            .await
            .unwrap();

        let after = get_key(&db, &key_id).await;
        assert_eq!(after.status, "revoked");
        assert!(after.credential_encrypted.is_none());
        assert!(after.access_token_encrypted.is_none());
        assert!(after.refresh_token_encrypted.is_none());
    }

    #[tokio::test]
    async fn sync_provider_token_skips_node_managed_keys() {
        let Some(db) = connect_test_database("user_api_key_svc_sync_skip_node").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let node_key_id = uuid::Uuid::new_v4().to_string();

        let key = provider_key(
            &node_key_id,
            &user_id,
            &provider_id,
            "active",
            "node_managed",
        );
        db.collection::<UserApiKey>(super::COLLECTION_NAME)
            .insert_one(key)
            .await
            .unwrap();

        // Insert a provider token with different values.
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(provider_token(&user_id, &provider_id).await)
            .await
            .unwrap();

        sync_provider_token_to_api_keys(&db, &test_encryption_keys(), &user_id, &provider_id)
            .await
            .unwrap();

        let after = get_key(&db, &node_key_id).await;
        // node_managed key should remain untouched.
        assert_eq!(after.credential_type, "node_managed");
        assert_eq!(after.status, "active");
        assert!(after.access_token_encrypted.is_none());
    }

    #[tokio::test]
    async fn create_api_key_source_defaults_to_user_created() {
        let Some(db) = connect_test_database("user_api_key_svc_source_default").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Default Source",
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        assert_eq!(key.source.as_deref(), Some("user_created"));
    }

    #[tokio::test]
    async fn create_api_key_preserves_custom_source() {
        let Some(db) = connect_test_database("user_api_key_svc_custom_source").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Migration Key",
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "active",
                source: Some("migration_provider_token"),
                source_id: Some("old-token-id"),
            },
        )
        .await
        .unwrap();

        assert_eq!(key.source.as_deref(), Some("migration_provider_token"));
        assert_eq!(key.source_id.as_deref(), Some("old-token-id"));
    }

    #[tokio::test]
    async fn update_api_key_label_and_credential_simultaneously() {
        let Some(db) = connect_test_database("user_api_key_svc_update_both").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Old",
                credential_type: "api_key",
                credential: "old-secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        super::update_api_key(
            &db,
            &enc,
            &user_id,
            &key.id,
            Some("New Label"),
            Some("new-secret"),
        )
        .await
        .unwrap();

        let after = super::get_api_key(&db, &user_id, &key.id).await.unwrap();
        assert_eq!(after.label, "New Label");
        let cred_bytes = crate::services::credential_record_service::CredentialRecord::key(&after)
            .decrypt(
                &enc,
                "credential_encrypted",
                after.credential_encrypted.as_ref().unwrap(),
            )
            .await
            .unwrap()
            .to_vec();
        assert_eq!(String::from_utf8(cred_bytes).unwrap(), "new-secret");
        assert_eq!(after.status, "active");
    }

    #[tokio::test]
    async fn create_api_key_bearer_type_stores_credential() {
        let Some(db) = connect_test_database("user_api_key_svc_bearer_create").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Bearer Token",
                credential_type: "bearer",
                credential: "Bearer xyz123",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        assert_eq!(key.credential_type, "bearer");
        assert!(key.credential_encrypted.is_some());
        // Bearer stores in credential_encrypted, not access_token_encrypted.
        assert!(key.access_token_encrypted.is_none());

        let cred_bytes = crate::services::credential_record_service::CredentialRecord::key(&key)
            .decrypt(
                &enc,
                "credential_encrypted",
                key.credential_encrypted.as_ref().unwrap(),
            )
            .await
            .unwrap()
            .to_vec();
        assert_eq!(String::from_utf8(cred_bytes).unwrap(), "Bearer xyz123");
    }

    #[tokio::test]
    async fn create_api_key_basic_type_round_trip() {
        let Some(db) = connect_test_database("user_api_key_svc_basic_create").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "Basic Auth",
                credential_type: "basic",
                credential: "user:pass",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        assert_eq!(key.credential_type, "basic");
        let cred_bytes = crate::services::credential_record_service::CredentialRecord::key(&key)
            .decrypt(
                &enc,
                "credential_encrypted",
                key.credential_encrypted.as_ref().unwrap(),
            )
            .await
            .unwrap()
            .to_vec();
        assert_eq!(String::from_utf8(cred_bytes).unwrap(), "user:pass");
    }

    #[tokio::test]
    async fn embed_byo_oauth_client_errors_when_no_pending_connection() {
        // The matched_count guard (B3 fix): embedding onto a connection that
        // vanished (or already carries creds) must FAIL loudly, not silently
        // return Ok — otherwise a later refresh would fall back to the platform
        // client and mint the wrong-client grant.
        let Some(db) = connect_test_database("user_api_key_embed_guard").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        // A pending connection key with no embedded creds.
        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "k",
                credential_type: "oauth2",
                credential: "",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: Some("prov"),
                connection_id: Some("conn-1"),
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "pending_auth",
                source: None,
                source_id: None,
            },
        )
        .await
        .unwrap();

        // Matching connection -> succeeds and embeds.
        super::embed_byo_oauth_client_on_connection(&db, &enc, "conn-1", "byo-id", None)
            .await
            .expect("embed onto matching pending connection should succeed");
        let after = db
            .collection::<super::UserApiKey>(super::COLLECTION_NAME)
            .find_one(mongodb::bson::doc! { "_id": &key.id })
            .await
            .unwrap()
            .unwrap();
        assert!(after.user_oauth_client_id_encrypted.is_some());

        // No such connection -> hard error (matched_count == 0).
        let err = super::embed_byo_oauth_client_on_connection(
            &db,
            &enc,
            "does-not-exist",
            "byo-id",
            None,
        )
        .await
        .expect_err("embed onto a missing connection must error");
        assert!(
            matches!(err, crate::errors::AppError::Conflict(_)),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn create_api_key_stamps_credential_source() {
        let Some(db) = connect_test_database("user_api_key_cred_source").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        async fn mk<'a>(
            db: &mongodb::Database,
            enc: &crate::crypto::aes::EncryptionKeys,
            user_id: &str,
            credential_type: &'a str,
            connection_id: Option<&'a str>,
            byo_id: Option<&'a str>,
            byo_secret: Option<&'a str>,
        ) -> super::UserApiKey {
            super::create_api_key(
                db,
                enc,
                user_id,
                super::CreateApiKeyParams {
                    label: "k",
                    credential_type,
                    credential: "",
                    access_token: None,
                    refresh_token: None,
                    token_scopes: None,
                    expires_at: None,
                    provider_config_id: Some("prov"),
                    connection_id,
                    oauth_client_id: byo_id,
                    oauth_client_secret: byo_secret,
                    status: "pending_auth",
                    source: None,
                    source_id: None,
                },
            )
            .await
            .unwrap()
        }

        // Managed OAuth connection (connection_id, no BYO) -> "platform".
        let platform = mk(&db, &enc, &user_id, "oauth2", Some("c1"), None, None).await;
        assert_eq!(platform.credential_source.as_deref(), Some("platform"));

        // BYO OAuth connection (client creds supplied) -> "byo".
        let byo = mk(
            &db,
            &enc,
            &user_id,
            "oauth2",
            Some("c2"),
            Some("id"),
            Some("sec"),
        )
        .await;
        assert_eq!(byo.credential_source.as_deref(), Some("byo"));

        // Non-OAuth key -> None.
        let api = mk(&db, &enc, &user_id, "api_key", None, None, None).await;
        assert_eq!(api.credential_source, None);
    }

    #[tokio::test]
    async fn delete_api_key_allows_when_service_inactive() {
        let Some(db) = connect_test_database("user_api_key_svc_delete_inactive_svc").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let key = super::create_api_key(
            &db,
            &enc,
            &user_id,
            super::CreateApiKeyParams {
                label: "key",
                credential_type: "api_key",
                credential: "secret",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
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

        // Insert an INACTIVE UserService referencing this key.
        let mut svc = crate::test_utils::test_user_service(
            &uuid::Uuid::new_v4().to_string(),
            &user_id,
            "inactive-svc",
            &uuid::Uuid::new_v4().to_string(),
            None,
            None,
        );
        svc.api_key_id = Some(key.id.clone());
        svc.is_active = false;
        db.collection::<crate::models::user_service::UserService>(super::USER_SERVICES)
            .insert_one(&svc)
            .await
            .unwrap();

        // Delete should succeed because the referencing service is inactive.
        super::delete_api_key(&db, &user_id, &key.id).await.unwrap();

        let err = super::get_api_key(&db, &user_id, &key.id)
            .await
            .expect_err("key should be gone");
        assert!(matches!(err, crate::errors::AppError::NotFound(_)));

        let updated_service = db
            .collection::<crate::models::user_service::UserService>(super::USER_SERVICES)
            .find_one(doc! { "_id": &svc.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            updated_service.api_key_id.as_deref(),
            Some(key.id.as_str()),
            "deleting an inactive credential must preserve the degraded aggregate reference"
        );
    }
}
