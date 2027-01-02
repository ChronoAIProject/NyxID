mod platform;
pub use platform::{
    create_platform_key, switch_credential_binding_for_actor,
    update_platform_connection_cosmetics_for_actor,
};
#[cfg(test)]
pub use platform::{
    set_platform_connection_active, set_platform_connection_active_for_actor,
    switch_credential_binding,
};
use std::collections::{HashMap, HashSet};

use chrono::Utc;
use futures::TryStreamExt;
use mongodb::bson::{self, doc};
use rand::RngExt;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::crypto::aes::EncryptionKeys;
use crate::errors::{AppError, AppResult, GrantCascadePayload, GrantCascadeSibling};
use crate::models::downstream_service::{
    COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
};
use crate::models::provider_config::{COLLECTION_NAME as PROVIDER_CONFIGS, ProviderConfig};
use crate::models::ssh_auth_mode::SshAuthMode;
use crate::models::user_api_key::{COLLECTION_NAME as USER_API_KEYS, UserApiKey};
use crate::models::user_endpoint::UserEndpoint;
use crate::models::user_provider_token::{
    COLLECTION_NAME as USER_PROVIDER_TOKENS, UserProviderToken,
};
use crate::models::user_service::{AUTO_PROVISION_SOURCE, UserService};
use crate::models::ws_frame_injection::WsFrameInjection;
use crate::services::{
    audit_service::{self, AuditActor},
    node_service, oauth_revocation,
    platform_key_service::{self, OwnerGrants},
    ssh_service, user_api_key_service, user_credentials_service, user_endpoint_service,
    user_service_service, user_token_service, ws_frame_injector,
};

const MAX_SERVICE_SLUG_LEN: usize = 80;

/// Provision the personal API-key import's endpoint, key and service in its
/// credential transaction. Retrying uses the reserved service ID; an existing
/// disabled/deleted service is never silently re-enabled by verification.
pub(crate) async fn provision_imported_api_key_in_transaction(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    session: &mut crate::services::service_history::transaction::Transaction,
    token: &UserProviderToken,
    catalog: &DownstreamService,
    service_id: &str,
) -> AppResult<()> {
    use crate::models::service_provider_requirement::{
        COLLECTION_NAME as REQUIREMENTS, ServiceProviderRequirement,
    };
    use crate::models::user_endpoint::COLLECTION_NAME as ENDPOINTS;
    use crate::models::user_service::COLLECTION_NAME as SERVICES;

    let services = crate::services::service_history::collection::<UserService>(db, SERVICES);
    if services
        .find_one(doc! {"_id":service_id,"user_id":&token.user_id})
        .session(&mut *session)
        .await?
        .is_some()
    {
        return Ok(());
    }
    if catalog.provider_config_id.as_deref() != Some(&token.provider_config_id)
        || !catalog.is_active
        || catalog.service_type != "http"
        || crate::services::retired_service_service::is_retired(catalog)
    {
        return Err(AppError::BadRequest(
            "A compatible personal API service is unavailable".into(),
        ));
    }
    user_endpoint_service::validate_endpoint_url(&catalog.base_url)?;
    if let Some(url) = &catalog.openapi_spec_url {
        user_endpoint_service::validate_openapi_spec_url(url)?;
    }
    let requirement = db
        .collection::<ServiceProviderRequirement>(REQUIREMENTS)
        .find_one(crate::services::provider_link_service::primary_requirement_filter(catalog))
        .session(&mut *session)
        .await?;
    let (auth_method, auth_key_name) = derive_effective_auth(catalog, requirement.as_ref());
    if auth_method != "bearer" || !auth_key_name.eq_ignore_ascii_case("authorization") {
        return Err(AppError::BadRequest(
            "OpenAI connection requires bearer authentication".into(),
        ));
    }
    let keys = crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS);
    let key = match keys.find_one(doc! {"user_id":&token.user_id,"source":"user_created","source_id":&token.id,"status":"active"})
        .session(&mut *session).await? {
        Some(key) => key,
        None => {
            let mut key = user_api_key_service::api_key_from_provider_token(encryption_keys, &token.user_id,
                "Codex API key", &token.provider_config_id, token).await?;
            // A confirmed reconnect gets a fresh key when the prior one was
            // deleted/revoked. Keep terminal keys and their audit identity.
            if token.state_version > 1 {
                key.source = Some("codex_import".into());
                key.source_id = Some(format!("{}:{}",token.id,token.state_version));
            }
            keys.insert_one(&key).session(&mut *session).await?;
            key
        }
    };
    let now = Utc::now();
    let endpoint = UserEndpoint {
        id: Uuid::new_v4().to_string(),
        user_id: token.user_id.clone(),
        label: "Codex API key".into(),
        url: catalog.base_url.clone(),
        catalog_service_id: Some(catalog.id.clone()),
        openapi_spec_url: catalog.openapi_spec_url.clone(),
        recommended_skills: None,
        created_at: now,
        updated_at: now,
    };
    let slug = format!("codex-openai-{}", service_id.replace('-', ""));
    if db
        .collection::<bson::Document>(crate::models::service_pool::COLLECTION_NAME)
        .find_one(doc! {"user_id":&token.user_id,"slug":&slug})
        .session(&mut *session)
        .await?
        .is_some()
    {
        return Err(AppError::ServicePoolSlugTaken(slug));
    }
    let identity = identity_config_from_downstream_service(catalog);
    let service = UserService {
        deleted_at: None,
        created_by: None,
        last_change: None,
        id: service_id.into(),
        user_id: token.user_id.clone(),
        slug,
        endpoint_id: endpoint.id.clone(),
        api_key_id: Some(key.id),
        credential_binding: None,
        auth_method,
        auth_key_name,
        catalog_service_id: Some(catalog.id.clone()),
        icon_url: None,
        node_id: None,
        node_priority: 0,
        service_type: "http".into(),
        ssh_auth_mode: SshAuthMode::ProxyOnly,
        admin_only: false,
        ssh_node_keys_stale: false,
        identity_propagation_mode: identity.identity_propagation_mode,
        identity_include_user_id: identity.identity_include_user_id,
        identity_include_email: identity.identity_include_email,
        identity_include_name: identity.identity_include_name,
        identity_jwt_audience: identity.identity_jwt_audience,
        forward_access_token: identity.forward_access_token,
        inject_delegation_token: identity.inject_delegation_token,
        delegation_token_scope: identity.delegation_token_scope,
        custom_user_agent: None,
        default_request_headers: None,
        ws_frame_injections: Vec::new(),
        is_active: true,
        source: Some("codex_import".into()),
        source_id: Some(service_id.into()),
        source_app_id: None,
        created_at: now,
        updated_at: now,
        state_version: 1,
        rotation_predecessor_id: None,
        credential_verification: None,
    };
    crate::services::service_history::collection::<UserEndpoint>(db, ENDPOINTS)
        .insert_one(&endpoint)
        .session(&mut *session)
        .await?;
    services.insert_one(&service).session(&mut *session).await?;
    Ok(())
}
const HUMAN_SLUG_SUFFIX_MAX: u8 = 9;
const RANDOM_SLUG_SUFFIX_ATTEMPTS: usize = 5;
const RANDOM_SLUG_SUFFIX_LEN: usize = 4;
const USER_SERVICE_SLUG_INSERT_RETRIES: usize = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SlugCollisionStrategy {
    PreserveExact,
    AutoDisambiguate,
}

/// Generate a clean slug base from a label so the first saved service keeps
/// the label-derived slug without random noise.
fn generate_slug_from_label(label: &str) -> String {
    let base: String = label
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");

    let base = if base.is_empty() {
        "service".to_string()
    } else {
        base
    };

    let truncated: String = base.chars().take(MAX_SERVICE_SLUG_LEN).collect();
    let truncated = truncated.trim_end_matches('-');
    if truncated.is_empty() {
        "service".to_string()
    } else {
        truncated.to_string()
    }
}

fn random_slug_suffix() -> String {
    let mut rng = crate::crypto::os_rng();
    (0..RANDOM_SLUG_SUFFIX_LEN)
        .map(|_| {
            let idx: u8 = rng.random_range(0..36);
            if idx < 10 {
                (b'0' + idx) as char
            } else {
                (b'a' + idx - 10) as char
            }
        })
        .collect()
}

fn slug_candidate_with_suffix(base_slug: &str, suffix: &str) -> String {
    let max_base_len = MAX_SERVICE_SLUG_LEN.saturating_sub(suffix.len() + 1);
    let trimmed_base: String = base_slug.chars().take(max_base_len).collect();
    let trimmed_base = trimmed_base.trim_end_matches('-');
    let prefix = if trimmed_base.is_empty() {
        "service"
    } else {
        trimmed_base
    };
    format!("{prefix}-{suffix}")
}

/// Keep normal service slugs readable; only add numbering and random entropy
/// after the preferred slug is already taken.
async fn resolve_unique_slug(
    db: &mongodb::Database,
    user_id: &str,
    base_slug: &str,
    strategy: SlugCollisionStrategy,
) -> AppResult<String> {
    let base_slug = match strategy {
        SlugCollisionStrategy::PreserveExact => {
            user_service_service::validate_slug(base_slug)?;
            base_slug.to_string()
        }
        SlugCollisionStrategy::AutoDisambiguate => {
            // Legacy catalog slugs may violate the stricter current validator
            // (historic `--` allowed, 64->80 cap). Sanitize quietly so auto-
            // derived paths never fail on data that predates this validator.
            match user_service_service::validate_slug(base_slug) {
                Ok(()) => base_slug.to_string(),
                Err(_) => generate_slug_from_label(base_slug),
            }
        }
    };

    if user_service_service::find_by_slug(db, user_id, &base_slug)
        .await?
        .is_none()
    {
        return Ok(base_slug);
    }

    if strategy == SlugCollisionStrategy::PreserveExact {
        return Err(exact_slug_conflict(&base_slug));
    }

    for n in 2..=HUMAN_SLUG_SUFFIX_MAX {
        let candidate = slug_candidate_with_suffix(&base_slug, &n.to_string());
        if user_service_service::find_by_slug(db, user_id, &candidate)
            .await?
            .is_none()
        {
            return Ok(candidate);
        }
    }

    for _ in 0..RANDOM_SLUG_SUFFIX_ATTEMPTS {
        let candidate = slug_candidate_with_suffix(&base_slug, &random_slug_suffix());
        if user_service_service::find_by_slug(db, user_id, &candidate)
            .await?
            .is_none()
        {
            return Ok(candidate);
        }
    }

    Err(AppError::Conflict(
        "Too many services with the same slug".to_string(),
    ))
}

fn exact_slug_conflict(slug: &str) -> AppError {
    AppError::Conflict(format!("Service slug '{slug}' is already in use"))
}

fn auto_provision_source_id(user_id: &str, catalog_service_id: &str) -> String {
    format!("{user_id}:{catalog_service_id}")
}

fn is_duplicate_key_error(error: &mongodb::error::Error) -> bool {
    if let mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(we)) =
        error.kind.as_ref()
    {
        return we.code == 11000;
    }
    false
}

fn is_duplicate_reserved_service_id_error(error: &mongodb::error::Error) -> bool {
    if let mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(we)) =
        error.kind.as_ref()
    {
        // MongoDB reports the unique `_id` index as `index: _id_` in the
        // duplicate-key message. This is distinct from the user-scoped
        // `(user_id, slug)` index, whose collision should keep using the
        // slug retry path.
        return we.code == 11000 && we.message.contains("index: _id_");
    }
    false
}

fn is_duplicate_reserved_service_id_app_error(error: &AppError) -> bool {
    matches!(error, AppError::DatabaseError(db_error) if is_duplicate_reserved_service_id_error(db_error))
}

fn is_duplicate_slug_app_error(error: &AppError) -> bool {
    matches!(error, AppError::DatabaseError(db_error) if is_duplicate_key_error(db_error) && !is_duplicate_reserved_service_id_error(db_error))
        || matches!(
            error,
            AppError::Conflict(message)
                if message.starts_with("You already have an active service with slug '")
        )
}

fn identity_config_from_downstream_service(
    service: &DownstreamService,
) -> user_service_service::IdentityConfig {
    crate::services::catalog_identity_service::effective_identity_config(service)
}

pub(super) fn is_legacy_auto_provisionable(
    service: &DownstreamService,
    has_any_provider_requirement: bool,
    has_required_provider_requirement: bool,
) -> bool {
    if super::retired_service_service::is_retired(service) {
        return false;
    }
    let is_truly_no_auth = service.is_active
        && service.auth_method == "none"
        && !service.requires_user_credential
        && (service.service_category == "connection" || service.service_category == "internal")
        && service.service_type == "http"
        && !has_required_provider_requirement;

    is_truly_no_auth
        || (!has_any_provider_requirement && platform_key_service::legacy_public_master(service))
}

pub(super) fn auto_provision_auth_snapshot(service: &DownstreamService) -> (&str, &str) {
    if platform_key_service::legacy_public_master(service) {
        (service.auth_method.as_str(), service.auth_key_name.as_str())
    } else {
        ("none", "")
    }
}

/// SSH-specific parameters for custom SSH service creation.
pub struct SshCreateParams<'a> {
    pub host: &'a str,
    pub port: u16,
    pub certificate_auth: bool,
    pub ssh_auth_mode: crate::models::ssh_auth_mode::SshAuthMode,
    pub principals: Vec<String>,
    pub certificate_ttl_minutes: u32,
}

/// Three-state representation for `openapi_spec_url` on create. The wire
/// format collapses "field absent" and "null" into the same value, so we
/// cannot round-trip the caller's intent through a bare `Option<String>`:
/// empty string must mean "opt out of catalog inheritance" while absent
/// must mean "inherit". Callers in the handler layer translate the HTTP
/// body into this enum.
#[derive(Clone, Debug)]
pub enum OpenApiSpecUrlInput<'a> {
    /// Field was omitted from the request. For catalog-backed keys, inherit
    /// the catalog entry's spec URL. For custom endpoints, store None.
    Inherit,
    /// Caller sent an empty string. Store None regardless of catalog default.
    Clear,
    /// Caller sent a non-empty URL.
    Set(&'a str),
}

/// User-provided OAuth Custom App credentials for `credential_mode: "user"`
/// providers (Lark / Feishu / Twitter). Three-state, mutually exclusive:
///
/// - `None`: caller did not supply BYO creds. For BYO providers this is
///   rejected upstream (see `create_key`); for other providers it's the
///   normal path.
/// - `Raw`: caller submitted a fresh client ID and secret. Explicit public
///   PKCE providers use an empty transient secret, stored as no encrypted
///   secret. Confidential providers require both values.
/// - `CopyFrom`: caller pointed at an existing `UserApiKey` to copy the
///   Custom App credentials from. Server-side decrypt-then-re-encrypt;
///   the client never sees or re-transmits the source secret. The source
///   must be owned by the same principal and must itself carry BYO creds
///   (legacy / provider-owned / credential-less placeholders are rejected).
pub enum OauthClientCredentialsInput<'a> {
    None,
    Raw {
        client_id: &'a str,
        client_secret: &'a str,
    },
    CopyFrom {
        source_key_id: &'a str,
    },
}

/// Resolve a `OauthClientCredentialsInput` into a concrete plaintext
/// `(client_id, client_secret)` pair suitable for passing into
/// `CreateApiKeyParams.oauth_client_id` / `oauth_client_secret`.
///
/// - `None` → `Ok(None)` (caller decides whether None is acceptable for
///   this provider).
/// - `Raw { client_id, client_secret }` → trim both; require a nonempty ID
///   and a secret only for confidential clients. Public clients reject secrets.
/// - `CopyFrom { source_key_id }` → loads the source `UserApiKey`,
///   verifies it is owned by `user_id` and carries
///   `user_oauth_client_id_encrypted` (so legacy / provider-owned /
///   credential-less placeholders are rejected), decrypts the pair, and
///   returns it. The plaintext stays in process memory only long enough
///   for the caller to encrypt it onto the new row.
async fn resolve_oauth_client_credentials_input(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    input: &OauthClientCredentialsInput<'_>,
    public_client: bool,
) -> AppResult<Option<(zeroize::Zeroizing<String>, zeroize::Zeroizing<String>)>> {
    use zeroize::Zeroizing;

    match input {
        OauthClientCredentialsInput::None => Ok(None),
        OauthClientCredentialsInput::Raw {
            client_id,
            client_secret,
        } => {
            let id = client_id.trim();
            let secret = client_secret.trim();
            if public_client && !secret.is_empty() {
                return Err(AppError::ValidationError(
                    "Public OAuth clients cannot use a client secret".into(),
                ));
            }
            if id.is_empty() || (!public_client && secret.is_empty()) {
                return Err(AppError::BadRequest(
                    "oauth_client_id and oauth_client_secret must be supplied together".into(),
                ));
            }
            Ok(Some((
                Zeroizing::new(id.to_string()),
                Zeroizing::new(secret.to_string()),
            )))
        }
        OauthClientCredentialsInput::CopyFrom { source_key_id } => {
            let trimmed = source_key_id.trim();
            if trimmed.is_empty() {
                return Err(AppError::ValidationError(
                    "copy_oauth_client_from must not be empty".to_string(),
                ));
            }
            // Ownership check is the same `(_id, user_id)` predicate used
            // by `get_api_key`. We surface NotFound (rather than Forbidden)
            // so existence of a foreign key is not leaked through the
            // error type — R9 / §12 of the design doc.
            let source =
                crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
                    .find_one(doc! { "_id": trimmed, "user_id": user_id })
                    .await?
                    .ok_or_else(|| {
                        AppError::NotFound(
                            "copy_oauth_client_from source key not found".to_string(),
                        )
                    })?;

            let enc_cid = source.user_oauth_client_id_encrypted.as_ref().ok_or_else(|| {
                AppError::BadRequest(
                    "Source key does not carry user-provided OAuth client credentials (it is legacy, provider-owned, or a credential-less placeholder)".to_string(),
                )
            })?;
            let enc_sec = source.user_oauth_client_secret_encrypted.as_ref();
            if !public_client && enc_sec.is_none() {
                return Err(AppError::BadRequest(
                    "Source key is missing the OAuth client_secret half of its credentials".into(),
                ));
            }
            if public_client && enc_sec.is_some() {
                return Err(AppError::BadRequest(
                    "Public OAuth clients cannot use a client secret".into(),
                ));
            }

            let record = super::credential_record_service::CredentialRecord::key(&source);
            let id = record
                .text(encryption_keys, "user_oauth_client_id_encrypted", enc_cid)
                .await?;
            let secret = match enc_sec {
                Some(value) => {
                    record
                        .text(encryption_keys, "user_oauth_client_secret_encrypted", value)
                        .await?
                }
                None => Zeroizing::new(String::new()),
            };
            Ok(Some((id, secret)))
        }
    }
}

/// Resolve the final OpenAPI spec URL to store, given the caller's intent,
/// whether the key is SSH-backed, and the catalog default (if any). Pulled
/// out of `create_key` so the three-state behaviour is unit-testable.
fn resolve_openapi_spec_url(
    input: &OpenApiSpecUrlInput<'_>,
    is_ssh: bool,
    catalog_default: Option<&str>,
) -> Option<String> {
    if is_ssh {
        return None;
    }
    match input {
        OpenApiSpecUrlInput::Inherit => catalog_default.map(str::to_string),
        OpenApiSpecUrlInput::Clear => None,
        OpenApiSpecUrlInput::Set(url) => Some(url.trim().to_string()),
    }
}

/// Result of creating a key (all 3 records).
pub struct CreateKeyResult {
    pub endpoint: UserEndpoint,
    pub api_key: Option<UserApiKey>,
    pub service: UserService,
    pub ssh_host: Option<String>,
    pub ssh_port: Option<u16>,
    pub ssh_ca_public_key: Option<String>,
    pub ssh_allowed_principals: Option<Vec<String>>,
    pub ssh_certificate_ttl_minutes: Option<u32>,
}

/// Combined view for GET /keys and GET /keys/:id.
#[derive(Debug)]
pub struct KeyView {
    pub offering_kind: crate::models::downstream_service::OfferingKind,
    pub id: String,
    pub label: String,
    pub slug: String,
    pub endpoint_url: String,
    pub endpoint_id: String,
    pub api_key_id: Option<String>,
    /// True when the service stores an `api_key_id` whose `UserApiKey` row is
    /// missing. This is a recoverable degraded state, not a no-auth service.
    pub credential_missing: bool,
    pub credential_binding: String,
    pub platform_key_available: bool,
    pub platform_key_pricing: Option<super::inference_service::LanePricingView>,
    pub byok_pricing: Option<super::inference_service::LanePricingView>,
    pub inference: Option<super::inference_service::InferenceView>,
    pub capabilities: Option<super::inference_service::ServiceCapabilitiesView>,
    pub credential_type: String,
    pub auth_method: String,
    pub auth_key_name: String,
    pub status: String,
    /// Cheap OAuth connection health derived from the stored expiry/status.
    /// `None` for non-OAuth credentials or OAuth rows without a known expiry.
    pub connection_status: Option<String>,
    pub catalog_service_id: Option<String>,
    pub catalog_service_slug: Option<String>,
    pub catalog_service_name: Option<String>,
    /// Per-connection icon override.
    pub icon_url: Option<String>,
    /// The catalog service's own icon, shown when there is no override.
    pub catalog_icon_url: Option<String>,
    pub node_id: Option<String>,
    pub node_priority: i32,
    pub service_type: String,
    pub ssh_auth_mode: SshAuthMode,
    pub ssh_node_keys_stale: bool,
    pub admin_only: bool,
    pub is_active: bool,
    pub identity_propagation_mode: String,
    pub identity_include_user_id: bool,
    pub identity_include_email: bool,
    pub identity_include_name: bool,
    pub identity_jwt_audience: Option<String>,
    pub forward_access_token: bool,
    pub inject_delegation_token: bool,
    pub delegation_token_scope: String,
    pub custom_user_agent: Option<String>,
    /// User-configured default request headers (NyxID#356). Returns only
    /// the user-owned entries; catalog-level admin defaults are surfaced
    /// separately on the catalog payload.
    pub default_request_headers:
        Option<Vec<crate::models::default_request_header::DefaultRequestHeader>>,
    /// User-configured WebSocket frame-auth injection rules. Empty means
    /// no user override; proxy resolution may still fall back to catalog
    /// rules for catalog-backed services.
    pub ws_frame_injections: Vec<WsFrameInjection>,
    pub auto_connected: bool,
    /// Developer app (OAuth client) ID that triggered this auto-provision.
    pub source_app_id: Option<String>,
    /// Human-readable name of the developer app (resolved from OauthClient).
    pub source_app_name: Option<String>,
    /// Per-add OAuth connection identifier. Present for multi-connection
    /// adds (oauth2 / device_code), `None` for legacy and non-OAuth keys.
    /// Surfaced so the UI can distinguish multiple connections to the
    /// same provider (e.g. two Lark Custom Apps) and so audit consumers
    /// can correlate `connection_id` from logs back to a visible key.
    pub connection_id: Option<String>,
    /// User-provided OAuth Custom App `client_id`, decrypted from
    /// `user_oauth_client_id_encrypted` when present. Returned for BYO
    /// providers (Lark / Feishu / Twitter) so the UI can show
    /// "App: cli_aaa…" and let users disambiguate connections without
    /// re-typing the credential. `None` otherwise. The client_secret is
    /// never surfaced (write-only across the API).
    pub oauth_client_id: Option<String>,
    /// Resolved OAuth app source, including legacy provider-token metadata.
    pub oauth_app_source: Option<String>,
    /// Scopes currently granted on this OAuth connection, parsed from the
    /// backing `UserApiKey.token_scopes`. Lets the connect UIs pre-select and
    /// lock the existing grant when adding scopes to an existing connection
    /// (append-only edit, NyxID#917 follow-up). `None` for non-OAuth keys or
    /// connections that never completed authorization.
    pub granted_scopes: Option<Vec<String>>,
    /// RFC3339 timestamp of the last fresh OAuth authorization on this
    /// connection (NyxID#917). Completion signal for the manage-scopes re-auth
    /// flow — advances when a new token lands, even if scopes don't change.
    pub last_authorized_at: Option<String>,
    pub expires_at: Option<String>,
    pub last_used_at: Option<String>,
    pub error_message: Option<String>,
    pub created_at: String,
    /// Authoritative timestamp of the latest committed `UserService` mutation.
    pub updated_at: String,
    /// Authoritative monotonic version for the user-service row. Legacy rows
    /// without the field report zero.
    pub state_version: i64,
    /// Credential-rotation predecessor (`UserApiKey` id). Absent when this
    /// service has never rotated its stored credential.
    pub rotation_predecessor_id: Option<String>,
    // SSH fields
    pub ssh_host: Option<String>,
    pub ssh_port: Option<u16>,
    pub ssh_ca_public_key: Option<String>,
    pub ssh_allowed_principals: Option<Vec<String>>,
    pub ssh_certificate_ttl_minutes: Option<u32>,
    /// User-supplied (or catalog-inherited) OpenAPI spec URL for endpoint
    /// discovery, lifted from `UserEndpoint.openapi_spec_url`.
    pub openapi_spec_url: Option<String>,
    /// Skill names lifted from `UserEndpoint.recommended_skills`.
    pub recommended_skills: Option<Vec<String>>,
    /// Provenance: personal credentials, or inherited from an org membership.
    /// Defaults to `Personal` for backward compatibility with single-key paths
    /// (`get_key`, post-create) which always operate on personally-owned keys.
    pub credential_source: user_service_service::CredentialSource,
}

/// Reject malformed adapter credentials before storing a catalog connection.
/// IFTTT requires a raw key; token-exchange services require the declared
/// credential fields. Other auth methods retain their existing validation.
pub(crate) fn validate_catalog_credential(
    svc: &DownstreamService,
    credential: &str,
) -> AppResult<()> {
    if svc.auth_method == nyxid_service_adapters::ifttt::AUTH_METHOD {
        nyxid_service_adapters::ifttt::validate_credential(credential)
            .map_err(|error| AppError::BadRequest(error.to_string()))?;
    }
    if svc.auth_method != "token_exchange" {
        return Ok(());
    }
    let exchange_config = svc.token_exchange_config.as_ref().ok_or_else(|| {
        AppError::Internal(format!(
            "Catalog service '{}' has auth_method=token_exchange but no \
             token_exchange_config. Contact an admin to fix the catalog entry.",
            svc.slug
        ))
    })?;
    if let Err(err) = crate::services::provider_token_exchange_service::parse_credential(
        credential,
        &exchange_config.credential_fields,
    ) {
        let field_list = exchange_config
            .credential_fields
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let first_field = exchange_config
            .credential_fields
            .first()
            .map(|f| f.name.as_str())
            .unwrap_or("field");
        return Err(AppError::BadRequest(format!(
            "'{}' requires the credential to be a JSON object with fields [{}]. \
             Older CLIs may only prompt for a single secret -- run `nyxid update` \
             to get the multi-field prompt. If you're calling /api/v1/keys directly, \
             send `credential` as a JSON string like '{{\"{}\":\"...\"}}'. \
             Underlying error: {err}",
            svc.slug, field_list, first_field
        )));
    }
    Ok(())
}

fn normalized_provider_credential_type(provider_type: &str) -> &'static str {
    match provider_type {
        "oauth2" | "device_code" => "oauth2",
        _ => "api_key",
    }
}

/// Compute the effective `(auth_method, auth_key_name)` for a catalog service.
///
/// For provider-delegated services, the `DownstreamService` itself stores
/// `auth_method = "none"` and `auth_key_name = ""` -- the real injection
/// method/key live on the `ServiceProviderRequirement`. Callers that need
/// to snapshot these onto a `UserService` or show them to the client must
/// derive the effective values here, matching
/// `catalog_service::build_catalog_entry`.
pub(crate) fn derive_effective_auth(
    svc: &DownstreamService,
    spr: Option<&crate::models::service_provider_requirement::ServiceProviderRequirement>,
) -> (String, String) {
    let auth_method = if svc.auth_method == "none" {
        spr.map(|r| r.injection_method.clone())
            .unwrap_or_else(|| svc.auth_method.clone())
    } else {
        svc.auth_method.clone()
    };
    let auth_key_name = if svc.auth_key_name.is_empty() {
        spr.and_then(|r| r.injection_key.clone())
            .unwrap_or_else(|| "Authorization".to_string())
    } else {
        svc.auth_key_name.clone()
    };
    (auth_method, auth_key_name)
}

fn direct_credential_type_from_auth_method(auth_method: &str) -> Option<&'static str> {
    match auth_method {
        "none" => None,
        "bearer" => Some("bearer"),
        "basic" => Some("basic"),
        _ => Some("api_key"),
    }
}

fn direct_credential_type_for_service(
    api_key: &UserApiKey,
    service: &UserService,
    provider: Option<&ProviderConfig>,
) -> Option<&'static str> {
    if service.service_type == "ssh" || api_key.credential_type == "ssh_certificate" {
        return None;
    }

    if let Some(provider) = provider {
        return Some(normalized_provider_credential_type(&provider.provider_type));
    }

    match api_key.credential_type.as_str() {
        "oauth2" => Some("oauth2"),
        "bearer" => Some("bearer"),
        "basic" => Some("basic"),
        "node_managed" => direct_credential_type_from_auth_method(&service.auth_method),
        _ => Some("api_key"),
    }
}

async fn find_existing_provider_token(
    db: &mongodb::Database,
    user_id: &str,
    provider_config_id: &str,
) -> AppResult<Option<UserProviderToken>> {
    db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
        .find_one(doc! {
            "user_id": user_id,
            "provider_config_id": provider_config_id,
            "status": { "$in": ["active", "expired", "refresh_failed"] },
        })
        .await
        .map_err(Into::into)
}

/// POST /api/v1/keys -- auto-provision endpoint + api_key + service from catalog or custom.
///
/// `user_id` is the *effective owner* of the new key (the actor for personal,
/// the org's user_id for `target_org_id`-scoped creation). `actor_user_id`
/// is the human/API key actually making the request -- used for the node
/// permission check inside `user_service_service::create_user_service` so
/// that an admin can route an org service through their personal node.
#[allow(clippy::too_many_arguments)]
pub async fn create_key(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    actor_user_id: &str,
    service_slug: Option<&str>,
    endpoint_url: Option<&str>,
    credential: &str,
    label: &str,
    slug_override: Option<&str>,
    auth_method: Option<&str>,
    auth_key_name: Option<&str>,
    node_id: Option<&str>,
    ssh_params: Option<SshCreateParams<'_>>,
    identity: Option<user_service_service::IdentityConfig>,
    openapi_spec_url: OpenApiSpecUrlInput<'_>,
    ws_frame_injections: Option<&[WsFrameInjection]>,
    admin_only: bool,
    oauth_client_credentials: OauthClientCredentialsInput<'_>,
    hosted_mode: bool,
) -> AppResult<CreateKeyResult> {
    create_key_inner(
        db,
        encryption_keys,
        user_id,
        actor_user_id,
        service_slug,
        endpoint_url,
        credential,
        label,
        slug_override,
        auth_method,
        auth_key_name,
        node_id,
        ssh_params,
        identity,
        openapi_spec_url,
        ws_frame_injections,
        admin_only,
        oauth_client_credentials,
        hosted_mode,
        None,
        None,
    )
    .await
}

/// Create a key while forcing the `UserService` identity to a previously
/// reserved assistant-action receipt id. The endpoint and credential rows
/// retain their normal generated identities.
#[allow(clippy::too_many_arguments)]
pub async fn create_key_with_service_id(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    actor_user_id: &str,
    service_slug: Option<&str>,
    endpoint_url: Option<&str>,
    credential: &str,
    label: &str,
    slug_override: Option<&str>,
    auth_method: Option<&str>,
    auth_key_name: Option<&str>,
    node_id: Option<&str>,
    ssh_params: Option<SshCreateParams<'_>>,
    identity: Option<user_service_service::IdentityConfig>,
    openapi_spec_url: OpenApiSpecUrlInput<'_>,
    ws_frame_injections: Option<&[WsFrameInjection]>,
    admin_only: bool,
    oauth_client_credentials: OauthClientCredentialsInput<'_>,
    hosted_mode: bool,
    service_id: &str,
) -> AppResult<CreateKeyResult> {
    create_key_inner(
        db,
        encryption_keys,
        user_id,
        actor_user_id,
        service_slug,
        endpoint_url,
        credential,
        label,
        slug_override,
        auth_method,
        auth_key_name,
        node_id,
        ssh_params,
        identity,
        openapi_spec_url,
        ws_frame_injections,
        admin_only,
        oauth_client_credentials,
        hosted_mode,
        Some(service_id),
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn create_key_inner(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    actor_user_id: &str,
    service_slug: Option<&str>,
    endpoint_url: Option<&str>,
    credential: &str,
    label: &str,
    slug_override: Option<&str>,
    auth_method: Option<&str>,
    auth_key_name: Option<&str>,
    node_id: Option<&str>,
    ssh_params: Option<SshCreateParams<'_>>,
    identity: Option<user_service_service::IdentityConfig>,
    openapi_spec_url: OpenApiSpecUrlInput<'_>,
    ws_frame_injections: Option<&[WsFrameInjection]>,
    admin_only: bool,
    oauth_client_credentials: OauthClientCredentialsInput<'_>,
    hosted_mode: bool,
    reserved_service_id: Option<&str>,
    hosted_link: Option<&crate::models::connect_link::ConnectLink>,
) -> AppResult<CreateKeyResult> {
    let node_id = node_id.filter(|nid| !nid.is_empty());
    if let Some(rules) = ws_frame_injections {
        ws_frame_injector::validate_rules(rules)?;
    }

    if auth_method == Some(nyxid_service_adapters::ifttt::AUTH_METHOD) && service_slug.is_none() {
        if ws_frame_injections.is_some_and(|rules| !rules.is_empty()) {
            return Err(AppError::BadRequest(
                "IFTTT does not support WebSocket frame injection".into(),
            ));
        }
        if !credential.is_empty() {
            nyxid_service_adapters::ifttt::validate_credential(credential)
                .map_err(|error| AppError::BadRequest(error.to_string()))?;
        }
        if let Some(url) = endpoint_url
            && !url.is_empty()
        {
            nyxid_service_adapters::ifttt::validate_destination(url)
                .map_err(|error| AppError::BadRequest(error.to_string()))?;
        }
        if let Some(cfg) = identity.as_ref() {
            user_service_service::validate_ifttt_identity(
                nyxid_service_adapters::ifttt::AUTH_METHOD,
                &cfg.identity_propagation_mode,
                cfg.forward_access_token,
                cfg.inject_delegation_token,
            )?;
        }
    }

    if auth_method == Some(nyxid_service_adapters::ifttt_mcp::AUTH_METHOD) && service_slug.is_none()
    {
        if node_id.is_some() {
            return Err(AppError::BadRequest(
                "IFTTT OAuth connections use server routing".into(),
            ));
        }
        nyxid_service_adapters::ifttt_mcp::validate_destination(endpoint_url.unwrap_or_default())
            .map_err(|error| AppError::BadRequest(error.to_string()))?;
        if ws_frame_injections.is_some_and(|rules| !rules.is_empty()) {
            return Err(AppError::BadRequest(
                "IFTTT does not support WebSocket frame injection".into(),
            ));
        }
        if let Some(cfg) = identity.as_ref() {
            user_service_service::validate_ifttt_identity(
                nyxid_service_adapters::ifttt_mcp::AUTH_METHOD,
                &cfg.identity_propagation_mode,
                cfg.forward_access_token,
                cfg.inject_delegation_token,
            )?;
        }
    }

    if let Some(node_id) = node_id {
        node_service::ensure_node_writable_by_actor(db, actor_user_id, node_id)
            .await
            .map_err(|error| match error {
                AppError::NodeNotFound(_) => AppError::NodeNotFound(format!(
                    "{node_id}; the stored node ID may be stale if the node was deleted or \
                     re-registered (for example, after a restore). Re-run node registration or \
                     pass the current node ID from 'nyxid node list'."
                )),
                other => other,
            })?;
    }

    if service_slug.is_none() {
        // Custom services have no public OAuth provider contract.
        resolve_oauth_client_credentials_input(
            db,
            encryption_keys,
            user_id,
            &oauth_client_credentials,
            false,
        )
        .await?;
    }

    if let Some(slug) = service_slug {
        // -- Catalog path --
        use crate::models::service_provider_requirement::{
            COLLECTION_NAME as SERVICE_PROVIDER_REQUIREMENTS, ServiceProviderRequirement,
        };

        let svc = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "slug": slug, "is_active": true })
            .await?
            .ok_or_else(|| AppError::NotFound(format!("Catalog service '{slug}' not found")))?;

        super::catalog_service::require_connection_access(db, user_id, &svc).await?;
        if user_id != actor_user_id {
            super::catalog_service::require_connection_access(db, actor_user_id, &svc).await?;
        }

        if matches!(
            svc.auth_method.as_str(),
            nyxid_service_adapters::ifttt::AUTH_METHOD
                | nyxid_service_adapters::ifttt_mcp::AUTH_METHOD
        ) {
            let cfg = identity
                .as_ref()
                .cloned()
                .unwrap_or_else(|| identity_config_from_downstream_service(&svc));
            user_service_service::validate_ifttt_identity(
                &svc.auth_method,
                &cfg.identity_propagation_mode,
                cfg.forward_access_token,
                cfg.inject_delegation_token,
            )?;
            if ws_frame_injections.is_some_and(|rules| !rules.is_empty()) {
                return Err(AppError::BadRequest(
                    "IFTTT does not support WebSocket frame injection".into(),
                ));
            }
        }
        if svc.auth_method == nyxid_service_adapters::ifttt_mcp::AUTH_METHOD {
            if node_id.is_some() {
                return Err(AppError::BadRequest(
                    "IFTTT OAuth connections use server routing".into(),
                ));
            }
            nyxid_service_adapters::ifttt_mcp::validate_destination(
                endpoint_url.unwrap_or(&svc.base_url),
            )
            .map_err(|error| AppError::BadRequest(error.to_string()))?;
        }
        let is_ssh = svc.service_type == "ssh";
        let provider = if let Some(ref pid) = svc.provider_config_id {
            db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
                .find_one(doc! { "_id": pid })
                .await?
        } else {
            None
        };
        if let Some(provider) = provider.as_ref().filter(|p| p.apex_profile.is_some()) {
            super::apex_oauth_service::validate_catalog(provider, &svc)?;
            if node_id.is_some()
                || !credential.is_empty()
                || endpoint_url.is_some()
                || !matches!(&oauth_client_credentials, OauthClientCredentialsInput::None)
            {
                return Err(AppError::BadRequest(
                    "Managed APEX requires its canonical server OAuth connection".into(),
                ));
            }
        }
        let provider_type = provider.as_ref().map(|p| p.provider_type.as_str());
        let provider_supports_byo = provider
            .as_ref()
            .is_some_and(crate::services::user_credentials_service::supports_user_credentials);
        let provider_requires_byo = provider
            .as_ref()
            .is_some_and(|p| p.credential_mode == "user");

        // BYO OAuth Custom App credentials. Resolved once up front so the
        // server-side copy lookup happens before any side effects. The
        // resulting plaintext pair (or `None`) is reused at every mint site
        // below. Plaintext stays in process memory only long enough to be
        // re-encrypted onto the new `UserApiKey` row.
        let byo_oauth_client_creds = resolve_oauth_client_credentials_input(
            db,
            encryption_keys,
            user_id,
            &oauth_client_credentials,
            provider_supports_byo
                && provider
                    .as_ref()
                    .is_some_and(super::oauth_flow::is_public_oauth_client),
        )
        .await?;
        let byo_supplied = byo_oauth_client_creds.is_some();
        let byo_oauth_client_id = byo_oauth_client_creds.as_ref().map(|(id, _)| id.as_str());
        let byo_oauth_client_secret = byo_oauth_client_creds
            .as_ref()
            .map(|(_, secret)| secret.as_str());

        // BYO OAuth Custom App credentials are only meaningful for
        // providers with `credential_mode` in {"user", "both"}. If the
        // caller supplied them for an admin-only provider (or a
        // catalog service with no provider config), reject with the
        // same wording as `PUT /providers/{id}/credentials` (§16.2).
        if byo_supplied && !provider_supports_byo {
            return Err(AppError::BadRequest(
                "This provider does not accept user-provided OAuth client credentials".to_string(),
            ));
        }
        let provider_requirement = db
            .collection::<ServiceProviderRequirement>(SERVICE_PROVIDER_REQUIREMENTS)
            .find_one(crate::services::provider_link_service::primary_requirement_filter(&svc))
            .await?;
        // Multi-connection: OAuth2 / device-code adds are ALWAYS
        // independent. We never reuse an existing provider token for
        // them — `create_key` mints a fresh `connection_id` below and
        // the wizard runs the full auth flow, so adding a second codex
        // / Lark service authorizes a separate account instead of
        // silently aliasing onto the first. Token reuse via
        // `find_existing_provider_token` stays ONLY for `api_key`-type
        // providers, which are out of scope for the multi-connection
        // work and keep their existing single-credential behavior.
        // A credential the caller just supplied always defines the new
        // connection; reuse is only a fallback when none was given.
        let existing_provider_token = if matches!(provider_type, Some("oauth2" | "device_code"))
            || !credential.trim().is_empty()
        {
            None
        } else if let Some(provider_config_id) = svc.provider_config_id.as_deref() {
            find_existing_provider_token(db, user_id, provider_config_id).await?
        } else {
            None
        };
        let is_truly_no_auth =
            !is_ssh && svc.auth_method == "none" && provider_requirement.is_none();

        // SSH services must be node-routed
        if is_ssh && node_id.is_none() {
            return Err(AppError::BadRequest(
                "SSH services must be routed through a node agent".to_string(),
            ));
        }

        // Determine endpoint URL
        let mut ep_url = if let Some(url) = endpoint_url {
            url.to_string()
        } else if is_ssh {
            // SSH: derive from SshServiceConfig
            svc.ssh_config
                .as_ref()
                .map(|c| format!("ssh://{}:{}", c.host, c.port))
                .unwrap_or_default()
        } else if node_id.is_some() {
            // Node-routed: endpoint URL stored on node, not on NyxID
            String::new()
        } else if provider.as_ref().is_some_and(|p| p.requires_gateway_url) {
            return Err(AppError::BadRequest(
                "This service requires an endpoint URL".to_string(),
            ));
        } else {
            svc.base_url.clone()
        };

        ep_url = user_endpoint_service::normalize_catalog_endpoint_url(Some(&svc.slug), &ep_url)?;

        if svc.auth_method == nyxid_service_adapters::ifttt::AUTH_METHOD && !ep_url.is_empty() {
            nyxid_service_adapters::ifttt::validate_destination(&ep_url)
                .map_err(|error| AppError::BadRequest(error.to_string()))?;
        }

        if endpoint_url.is_some() && node_id.is_none() {
            crate::services::url_validation::validate_user_endpoint_url(
                &ep_url,
                hosted_mode,
                "endpoint_url",
            )
            .await?;
        }

        // Determine credential type
        let node_managed_credential = node_id.is_some() && credential.is_empty();

        if node_id.is_some() && svc.provider_config_id.is_some() && !credential.is_empty() {
            return Err(AppError::BadRequest(
                "Node-routed provider services must be authorized on the node agent. Do not send the credential to NyxID."
                    .to_string(),
            ));
        }

        // Validate: credential required for direct routing (non-SSH, non-node-managed)
        let can_defer_direct_credential = existing_provider_token.is_some()
            || matches!(provider_type, Some("oauth2" | "device_code"));
        if credential.is_empty()
            && node_id.is_none()
            && !is_ssh
            && !can_defer_direct_credential
            && !is_truly_no_auth
        {
            return Err(AppError::BadRequest(
                "Credential is required for direct routing (or select a node)".to_string(),
            ));
        }

        // Validate: `token_exchange` services require the credential to be
        // a JSON object matching the catalog's declared credential fields.
        // See `validate_catalog_credential` for the full
        // rationale and the upgrade message old clients get.
        if !credential.is_empty() && !node_managed_credential {
            validate_catalog_credential(&svc, credential)?;
        }

        let requested_slug = match slug_override {
            Some(slug) if !slug.is_empty() => (slug, SlugCollisionStrategy::PreserveExact),
            _ => (svc.slug.as_str(), SlugCollisionStrategy::AutoDisambiguate),
        };

        // Determine provider_config_id for the api key
        let provider_config_id = svc.provider_config_id.as_deref();

        // Create all three records. Resolution is centralised in
        // `resolve_openapi_spec_url` so the SSH / inherit / clear / set
        // matrix is covered by unit tests.
        let resolved_spec_url =
            resolve_openapi_spec_url(&openapi_spec_url, is_ssh, svc.openapi_spec_url.as_deref());
        let endpoint = user_endpoint_service::create_endpoint(
            db,
            user_id,
            label,
            &ep_url,
            Some(&svc.id),
            resolved_spec_url.as_deref(),
        )
        .await?;

        let api_key = if is_truly_no_auth {
            None
        } else if !node_managed_credential {
            let credential_type = if is_ssh {
                "ssh_certificate".to_string()
            } else if let Some(ref token) = existing_provider_token {
                match token.token_type.as_str() {
                    "oauth2" => "oauth2".to_string(),
                    _ => "api_key".to_string(),
                }
            } else if matches!(provider_type, Some("oauth2" | "device_code")) {
                "oauth2".to_string()
            } else if let Some(kind) = provider_type {
                normalized_provider_credential_type(kind).to_string()
            } else {
                svc.auth_type.as_deref().unwrap_or("api_key").to_string()
            };

            if let Some(ref provider_token) = existing_provider_token {
                Some(
                    user_api_key_service::create_api_key_from_provider_token(
                        db,
                        encryption_keys,
                        user_id,
                        label,
                        provider_config_id.expect("provider token implies provider config"),
                        provider_token,
                    )
                    .await?,
                )
            } else {
                let pending_oauth = matches!(provider_type, Some("oauth2" | "device_code"))
                    && credential.is_empty()
                    && node_id.is_none();
                // Multi-connection: a fresh pending OAuth/device-code add
                // gets its own `connection_id`. The wizard's OAuth-initiate
                // call threads this id into the `OAuthState`, and the
                // callback writes the resulting token straight onto THIS
                // `UserApiKey` (via `write_oauth_tokens_to_key`) — never
                // onto `user_provider_tokens`. That is what lets two codex
                // / Lark services coexist with independent tokens. Adds
                // that aren't pending OAuth (api_key providers, or an
                // OAuth add with an inline credential) stay connection-less
                // and follow the legacy path.
                let connection_id = pending_oauth.then(|| uuid::Uuid::new_v4().to_string());

                // BYO Custom App credentials are REQUIRED for multi-connection
                // `credential_mode: "user"` providers (Lark / Feishu / Twitter):
                // without them the authorize-URL + token-exchange + refresh
                // paths have no client_id to use, and the connection would
                // be unusable. We enforce the gate only when we are actually
                // minting a multi-connection placeholder (`pending_oauth`),
                // so non-OAuth adds aren't affected.
                if pending_oauth && provider_requires_byo && !byo_supplied {
                    return Err(AppError::BadRequest(
                        "This provider requires user-provided OAuth client credentials (oauth_client_id + oauth_client_secret, or copy_oauth_client_from an existing connection)".to_string(),
                    ));
                }
                // Only attach BYO creds to a multi-connection mint. A
                // legacy / inline-credential add on a "both" provider
                // shouldn't end up with BYO creds glued onto a row that
                // still resolves via `user_provider_credentials`.
                let (byo_id_for_key, byo_secret_for_key) = if pending_oauth {
                    (byo_oauth_client_id, byo_oauth_client_secret)
                } else {
                    (None, None)
                };
                Some(
                    user_api_key_service::create_api_key(
                        db,
                        encryption_keys,
                        user_id,
                        user_api_key_service::CreateApiKeyParams {
                            label,
                            credential_type: &credential_type,
                            credential,
                            access_token: (credential_type == "oauth2" && !credential.is_empty())
                                .then_some(credential),
                            refresh_token: None,
                            token_scopes: None,
                            expires_at: None,
                            provider_config_id,
                            connection_id: connection_id.as_deref(),
                            oauth_client_id: byo_id_for_key,
                            oauth_client_secret: byo_secret_for_key,
                            status: if pending_oauth {
                                "pending_auth"
                            } else {
                                "active"
                            },
                            source: Some("user_created"),
                            source_id: None,
                        },
                    )
                    .await?,
                )
            }
        } else {
            Some(
                user_api_key_service::create_api_key(
                    db,
                    encryption_keys,
                    user_id,
                    user_api_key_service::CreateApiKeyParams {
                        label,
                        credential_type: "node_managed",
                        credential,
                        access_token: None,
                        refresh_token: None,
                        token_scopes: None,
                        expires_at: None,
                        provider_config_id,
                        connection_id: None,
                        oauth_client_id: None,
                        oauth_client_secret: None,
                        status: "active",
                        source: Some("user_created"),
                        source_id: None,
                    },
                )
                .await?,
            )
        };

        let catalog_identity =
            identity.unwrap_or_else(|| identity_config_from_downstream_service(&svc));

        // Snapshot the *effective* auth_method / auth_key_name onto the
        // UserService. The `DownstreamService` itself stores `auth_method
        // = "none"` for provider-delegated catalog entries (Anthropic,
        // OpenAI, Gemini, ...) and instead carries the real injection
        // config on the `ServiceProviderRequirement`. The proxy reads
        // `auth_method` directly off the UserService snapshot -- if we
        // snapshot the raw "none" we'd never inject the credential at
        // proxy time even though the user stored a valid `UserApiKey`.
        // Mirrors `catalog_service::build_catalog_entry` exactly so the
        // auth shape the frontend sees in the catalog equals what the
        // proxy actually applies.
        let (snap_auth_method, snap_auth_key_name) =
            derive_effective_auth(&svc, provider_requirement.as_ref());
        let endpoint_id = endpoint.id.clone();
        let api_key_id = api_key.as_ref().map(|k| k.id.clone());
        let catalog_service_id = svc.id.clone();
        let service_type = svc.service_type.clone();
        let ssh_auth_mode = if service_type == "ssh" {
            svc.ssh_config
                .as_ref()
                .map(|ssh| ssh.ssh_auth_mode)
                .unwrap_or_default()
        } else {
            SshAuthMode::ProxyOnly
        };
        let base_slug = requested_slug.0.to_string();
        let strategy = requested_slug.1;
        let retry_node_id = node_id.map(str::to_string);
        let mut attempts_left = USER_SERVICE_SLUG_INSERT_RETRIES;
        let service = loop {
            let resolved_slug = resolve_unique_slug(db, user_id, &base_slug, strategy).await?;
            match user_service_service::create_user_service_with_id(
                db,
                user_id,
                actor_user_id,
                &resolved_slug,
                &endpoint_id,
                api_key_id.as_deref(),
                &snap_auth_method,
                &snap_auth_key_name,
                Some(&catalog_service_id),
                retry_node_id.as_deref(),
                0,
                &service_type,
                ssh_auth_mode,
                None,
                None,
                None,
                &catalog_identity,
                ws_frame_injections,
                admin_only,
                reserved_service_id,
                None,
            )
            .await
            {
                Ok(service) => break service,
                Err(error) if is_duplicate_reserved_service_id_app_error(&error) => {
                    return Err(AppError::Conflict(
                        "reserved service identity already exists".to_string(),
                    ));
                }
                Err(error) if is_duplicate_slug_app_error(&error) => {
                    if attempts_left == 0 || strategy == SlugCollisionStrategy::PreserveExact {
                        return Err(exact_slug_conflict(&resolved_slug));
                    }
                    attempts_left -= 1;
                }
                Err(error) => return Err(error),
            }
        };

        let (
            ssh_host,
            ssh_port,
            ssh_ca_public_key,
            ssh_allowed_principals,
            ssh_certificate_ttl_minutes,
        ) = if is_ssh {
            svc.ssh_config
                .as_ref()
                .map(|ssh| {
                    (
                        Some(ssh.host.clone()),
                        Some(ssh.port),
                        ssh.ca_public_key.clone(),
                        Some(ssh.allowed_principals.clone()),
                        Some(ssh.certificate_ttl_minutes),
                    )
                })
                .unwrap_or_default()
        } else {
            Default::default()
        };

        Ok(CreateKeyResult {
            endpoint,
            api_key,
            service,
            ssh_host,
            ssh_port,
            ssh_ca_public_key,
            ssh_allowed_principals,
            ssh_certificate_ttl_minutes,
        })
    } else if let Some(ssh) = ssh_params {
        // -- Custom SSH path --
        if node_id.is_none() {
            return Err(AppError::BadRequest(
                "SSH services must be routed through a node agent".to_string(),
            ));
        }

        let requested_slug = match slug_override {
            Some(slug) if !slug.is_empty() => {
                (slug.to_string(), SlugCollisionStrategy::PreserveExact)
            }
            _ => (
                generate_slug_from_label(label),
                SlugCollisionStrategy::AutoDisambiguate,
            ),
        };

        // Build SSH config (generates CA keypair)
        let ds_id = Uuid::new_v4().to_string();
        let built_ssh_config = ssh_service::build_ssh_config(
            encryption_keys,
            &ds_id,
            None,
            ssh_service::SshConfigInput {
                host: ssh.host,
                port: ssh.port,
                certificate_auth_enabled: ssh.certificate_auth,
                ssh_auth_mode: Some(ssh.ssh_auth_mode),
                certificate_ttl_minutes: ssh.certificate_ttl_minutes,
                allowed_principals: &ssh.principals,
            },
        )
        .await?;

        let now = Utc::now();
        let base_url = ssh_service::target_base_url(&built_ssh_config.host, built_ssh_config.port);
        let empty_credential = super::catalog_credential_record_service::empty_credential(
            encryption_keys,
            &ds_id,
            user_id,
        )
        .await?;
        let internal_ds_slug = format!("_ssh_{ds_id}");
        let ds = DownstreamService {
            secret_context_versions: Default::default(),
            offering_kind: Default::default(),
            topics: Vec::new(),
            supplier: None,
            import_source: None,
            destination_targets: Default::default(),
            owner_user_id: None,
            recommended_skill_refs: None,
            skills_revision: 0,
            id: ds_id.clone(),
            name: label.to_string(),
            // New SSH rows keep an internal UUID-derived backing slug so the
            // global `downstream_services.slug` index never blocks two users
            // from sharing the same visible `UserService.slug`. Legacy SSH
            // rows may still carry human-readable slugs until a later cleanup.
            slug: internal_ds_slug,
            description: None,
            base_url: base_url.clone(),
            service_type: "ssh".to_string(),
            visibility: "private".to_string(),
            auth_method: "none".to_string(),
            auth_type: Some("ssh".to_string()),
            auth_scheme: None,
            auth_key_name: String::new(),
            credential_encrypted: empty_credential,
            platform_key: None,
            openapi_spec_url: None,
            asyncapi_spec_url: None,
            streaming_supported: false,
            ssh_config: Some(built_ssh_config.clone()),
            oauth_client_id: None,
            service_category: "internal".to_string(),
            requires_user_credential: false,
            is_active: true,
            deactivation_cleanup_pending_at: None,
            created_by: user_id.to_string(),
            caller_token_approved_destinations: Default::default(),
            approved_private_base_url: None,
            catalog_manager_created: false,
            tools_manager_created: false,
            icon_url: None,
            tools_credential_frozen: false,
            identity_propagation_mode: "none".to_string(),
            identity_include_user_id: false,
            identity_include_email: false,
            identity_include_name: false,
            identity_include_principal: false,
            identity_include_client: false,
            identity_jwt_audience: None,
            identity_token_issuer: None,
            forward_access_token: false,
            inject_delegation_token: false,
            delegation_token_scope: "llm:proxy".to_string(),
            provider_config_id: None,
            homepage_url: None,
            repository_url: None,
            issues_url: None,
            capabilities: None,
            inference: None,
            git_http: None,
            concurrency_policy: None,
            inference_admin_modified: false,
            credential_verification: None,
            credential_verification_admin_modified: false,
            billing: None,
            auth_notes: None,
            known_limitations: None,
            required_permissions: None,
            examples_url: None,
            recommended_skills: None,
            custom_user_agent: None,
            default_request_headers: None,
            ws_frame_injections: Vec::new(),
            developer_app_ids: None,
            introspection_client_ids: None,
            token_exchange_config: None,
            anonymous_endpoints: Vec::new(),
            proxy_operation_policy: None,
            created_at: now,
            updated_at: now,
        };
        // Custom SSH services don't have OpenAPI specs; ignore any URL sent.
        let endpoint = user_endpoint_service::create_endpoint(
            db,
            user_id,
            label,
            &base_url,
            Some(&ds_id),
            None,
        )
        .await?;

        let api_key = user_api_key_service::create_api_key(
            db,
            encryption_keys,
            user_id,
            user_api_key_service::CreateApiKeyParams {
                label,
                credential_type: "ssh_certificate",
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
                source: Some("user_created"),
                source_id: None,
            },
        )
        .await?;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&ds)
            .await?;
        let endpoint_id = endpoint.id.clone();
        let api_key_id = api_key.id.clone();
        let base_slug = requested_slug.0.clone();
        let strategy = requested_slug.1;
        let retry_node_id = node_id.map(str::to_string);
        let mut attempts_left = USER_SERVICE_SLUG_INSERT_RETRIES;
        let service = loop {
            let resolved_slug = resolve_unique_slug(db, user_id, &base_slug, strategy).await?;
            match user_service_service::create_user_service_with_id(
                db,
                user_id,
                actor_user_id,
                &resolved_slug,
                &endpoint_id,
                Some(&api_key_id),
                "none",
                "",
                Some(&ds_id),
                retry_node_id.as_deref(),
                0,
                "ssh",
                built_ssh_config.ssh_auth_mode,
                None,
                None,
                None,
                &user_service_service::IdentityConfig::none(),
                ws_frame_injections,
                admin_only,
                reserved_service_id,
                None,
            )
            .await
            {
                Ok(service) => break service,
                Err(error) if is_duplicate_reserved_service_id_app_error(&error) => {
                    return Err(AppError::Conflict(
                        "reserved service identity already exists".to_string(),
                    ));
                }
                Err(error) if is_duplicate_slug_app_error(&error) => {
                    if attempts_left == 0 || strategy == SlugCollisionStrategy::PreserveExact {
                        return Err(exact_slug_conflict(&resolved_slug));
                    }
                    attempts_left -= 1;
                }
                Err(error) => return Err(error),
            }
        };

        Ok(CreateKeyResult {
            endpoint,
            api_key: Some(api_key),
            service,
            ssh_host: Some(built_ssh_config.host),
            ssh_port: Some(built_ssh_config.port),
            ssh_ca_public_key: built_ssh_config.ca_public_key,
            ssh_allowed_principals: Some(built_ssh_config.allowed_principals),
            ssh_certificate_ttl_minutes: Some(built_ssh_config.certificate_ttl_minutes),
        })
    } else {
        // -- Custom HTTP path --
        let ep_url = endpoint_url.unwrap_or("");
        if ep_url.is_empty() && node_id.is_none() {
            return Err(AppError::BadRequest(
                "endpoint_url is required for custom endpoints without node routing".to_string(),
            ));
        }
        // Skip URL validation for node-routed services: the URL is delivered
        // to the node agent and never used by NyxID's outbound HTTP client.
        if node_id.is_none() && !ep_url.is_empty() {
            crate::services::url_validation::validate_user_endpoint_url(
                ep_url,
                hosted_mode,
                "endpoint_url",
            )
            .await?;
        }

        let requested_slug = match slug_override {
            Some(slug) if !slug.is_empty() => {
                (slug.to_string(), SlugCollisionStrategy::PreserveExact)
            }
            _ => (
                generate_slug_from_label(label),
                SlugCollisionStrategy::AutoDisambiguate,
            ),
        };
        let am = auth_method.unwrap_or("bearer").to_string();
        let akn = auth_key_name.unwrap_or("Authorization").to_string();
        let is_no_auth = am == "none";

        if user_service_service::auth_method_requires_key_name(&am) && akn.trim().is_empty() {
            return Err(AppError::ValidationError(
                user_service_service::auth_key_name_required_message(&am),
            ));
        }

        // Validate: credential required for direct routing unless no-auth
        if credential.is_empty() && node_id.is_none() && !is_no_auth {
            return Err(AppError::BadRequest(
                "Credential is required for direct routing (or select a node)".to_string(),
            ));
        }

        // Custom HTTP path: no catalog default exists, so the resolver
        // collapses Inherit/Clear to None and only a Set is stored.
        let custom_spec_url = resolve_openapi_spec_url(&openapi_spec_url, false, None);
        let endpoint = user_endpoint_service::build_endpoint(
            user_id,
            label,
            ep_url,
            None,
            custom_spec_url.as_deref(),
        )?;

        // Skip api key creation for no-auth custom endpoints
        let api_key = if is_no_auth {
            None
        } else {
            let credential_type = if credential.is_empty() && node_id.is_some() {
                "node_managed"
            } else {
                "api_key"
            };

            Some(
                user_api_key_service::build_api_key(
                    encryption_keys,
                    user_id,
                    user_api_key_service::CreateApiKeyParams {
                        label,
                        credential_type,
                        credential,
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
                .await?,
            )
        };

        // A hosted link must commit the backing rows and terminal claim together.
        // Ordinary setup retains its existing independent writes.
        if hosted_link.is_none() {
            super::service_history::collection::<UserEndpoint>(
                db,
                crate::models::user_endpoint::COLLECTION_NAME,
            )
            .insert_one(&endpoint)
            .await?;
            if let Some(key) = &api_key {
                super::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
                    .insert_one(key)
                    .await
                    .map_err(super::api_key_mutation_service::map_transaction_error)?;
            }
        }
        let custom_identity = identity.unwrap_or_else(user_service_service::IdentityConfig::none);
        let endpoint_id = endpoint.id.clone();
        let api_key_id = api_key.as_ref().map(|k| k.id.clone());
        let base_slug = requested_slug.0.clone();
        let strategy = requested_slug.1;
        let retry_node_id = node_id.map(str::to_string);
        let mut attempts_left = USER_SERVICE_SLUG_INSERT_RETRIES;
        let service = loop {
            let resolved_slug = resolve_unique_slug(db, user_id, &base_slug, strategy).await?;
            match user_service_service::create_user_service_with_id(
                db,
                user_id,
                actor_user_id,
                &resolved_slug,
                &endpoint_id,
                api_key_id.as_deref(),
                &am,
                &akn,
                None,
                retry_node_id.as_deref(),
                0,
                "http",
                SshAuthMode::ProxyOnly,
                hosted_link
                    .and_then(|l| l.requesting_app_id.as_ref())
                    .map(|_| "connect_link"),
                hosted_link
                    .filter(|l| l.requesting_app_id.is_some())
                    .map(|l| l.id.as_str()),
                hosted_link.and_then(|l| l.requesting_app_id.as_deref()),
                &custom_identity,
                ws_frame_injections,
                admin_only,
                reserved_service_id,
                hosted_link.map(|link| user_service_service::HostedResources {
                    link,
                    endpoint: &endpoint,
                    key: api_key.as_ref(),
                }),
            )
            .await
            {
                Ok(service) => break service,
                Err(error) if is_duplicate_reserved_service_id_app_error(&error) => {
                    return Err(AppError::Conflict(
                        "reserved service identity already exists".to_string(),
                    ));
                }
                Err(error) if is_duplicate_slug_app_error(&error) => {
                    if attempts_left == 0 || strategy == SlugCollisionStrategy::PreserveExact {
                        return Err(exact_slug_conflict(&resolved_slug));
                    }
                    attempts_left -= 1;
                }
                Err(error) => return Err(error),
            }
        };

        Ok(CreateKeyResult {
            endpoint,
            api_key,
            service,
            ssh_host: None,
            ssh_port: None,
            ssh_ca_public_key: None,
            ssh_allowed_principals: None,
            ssh_certificate_ttl_minutes: None,
        })
    }
}

async fn cleanup_auto_provision_endpoint(db: &mongodb::Database, user_id: &str, endpoint_id: &str) {
    if let Err(error) = crate::services::service_history::collection::<mongodb::bson::Document>(
        db,
        crate::models::user_endpoint::COLLECTION_NAME,
    )
    .delete_one(doc! { "_id": endpoint_id, "user_id": user_id })
    .await
    {
        tracing::warn!(
            endpoint_id = %endpoint_id,
            user_id = %user_id,
            error = %error,
            "Failed to clean up auto-provisioned endpoint"
        );
    }
}

/// Auto-provision UserEndpoint + UserService for catalog services that are
/// callable without a user-owned credential.
/// Called lazily on list_keys. Idempotent: skips services already provisioned.
///
/// Explicit platform configurations use the request's owner grants. No-auth
/// services can inherit an org grant for a personal row without a credential.
/// Without a platform configuration, eligible services are:
/// - Truly no-auth services: `auth_method == "none"` on the DownstreamService
///   AND no required `ServiceProviderRequirement` exists.
/// - Public internal services with a catalog master credential:
///   `visibility == "public"`, `service_category == "internal"`,
///   `auth_method != "none"`, and no per-user credential requirement.
///   Legacy rows without `platform_key` also require no `ServiceProviderRequirement`.
///
/// Visibility rules for services without a platform configuration:
/// - Public eligible services: auto-provision for all users.
/// - Private services with `developer_app_ids`: only auto-provision if the user
///   has an active consent for at least one of those OAuth clients (developer apps).
///   The matched app ID is stored as `source_app_id` on the UserService.
/// - Private services without `developer_app_ids`: never auto-provision.
///
/// Reconciliation runs first: any previously auto-provisioned services whose
/// catalog entry is no longer eligible are deleted (not deactivated). Deletion
/// allows re-provisioning if the user becomes eligible again later. Users
/// cannot deactivate auto-connected services themselves (the handler rejects
/// PUT/DELETE on auto-connected keys), so existing rows for a given
/// `(user_id, catalog_service_id)` pair are always either active (valid) or
/// absent (deleted by reconciliation / never created).
pub async fn auto_provision_no_auth_services(
    db: &mongodb::Database,
    user_id: &str,
) -> AppResult<()> {
    let grants = OwnerGrants::load_for_listing(db, user_id).await?;
    let providers = platform_key_service::load_providers(db).await?;
    auto_provision_with_grants(db, user_id, &grants, &providers).await
}

/// Consent review may match existing shared connections but must never
/// provision or reconcile an organization on the person's behalf.
pub(crate) async fn auto_provision_personal_services(
    db: &mongodb::Database,
    user_id: &str,
) -> AppResult<()> {
    // Memberships can authorize a personal no-auth row even though consent
    // review must not walk the org owners.
    let memberships = super::org_service::list_memberships_for_member(db, user_id, false).await?;
    let (grants, actor) =
        OwnerGrants::from_memberships_with_actor(db, user_id, &memberships).await?;
    if !actor.is_some_and(|user| user.user_type.is_person()) {
        return Ok(());
    }
    let providers = platform_key_service::load_providers(db).await?;
    crate::services::service_history::context::scope(
        crate::services::service_history::context::system("automatic_service_provisioning"),
        Box::pin(auto_provision_owner_services(
            db, user_id, false, &grants, &providers,
        )),
    )
    .await
}

pub(crate) async fn auto_provision_with_grants(
    db: &mongodb::Database,
    user_id: &str,
    grants: &OwnerGrants,
    providers: &HashMap<String, ProviderConfig>,
) -> AppResult<()> {
    crate::services::service_history::context::scope(
        crate::services::service_history::context::system("automatic_service_provisioning"),
        async {
            Box::pin(auto_provision_owner_services(
                db, user_id, false, grants, providers,
            ))
            .await?;
            for membership in grants.memberships().iter().filter(|m| m.role.can_proxy()) {
                Box::pin(auto_provision_owner_services(
                    db,
                    &membership.org_user_id,
                    true,
                    grants,
                    providers,
                ))
                .await?;
            }
            Ok(())
        },
    )
    .await
}

async fn auto_provision_owner_services(
    db: &mongodb::Database,
    user_id: &str,
    explicit_platform_only: bool,
    grants: &OwnerGrants,
    providers: &HashMap<String, ProviderConfig>,
) -> AppResult<()> {
    use crate::models::service_provider_requirement::{
        COLLECTION_NAME as SERVICE_PROVIDER_REQUIREMENTS, ServiceProviderRequirement,
    };

    // Reconcile first: delete any previously auto-provisioned services whose
    // catalog entry is no longer eligible (deleted, deactivated, changed auth
    // method, gained a blocking SPR, went private without consent, etc). This is
    // fully independent of the provisioning pipeline below.
    reconcile_stale_auto_provisions(db, user_id, grants, providers).await;
    super::catalog_endpoint_service::reconcile_owner(db, user_id).await;

    // Find all active catalog services that could be user-callable without a
    // user-owned credential. The finer auth/provider-requirement predicate is
    // applied in memory below.
    let all_candidates: Vec<DownstreamService> = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find(doc! {
            "is_active": true, "service_type": "http",
            "$or": [
                { "platform_key": { "$ne": null } },
                { "requires_user_credential": false },
            ],
        })
        .await?
        .try_collect()
        .await?;
    let mut candidates = Vec::new();
    for candidate in all_candidates {
        // Inherited org traversal is new; preserve legacy personal-only provisioning.
        if explicit_platform_only && candidate.platform_key.is_none() {
            continue;
        }
        if candidate.platform_key.is_some() {
            let provider = candidate
                .provider_config_id
                .as_ref()
                .and_then(|id| providers.get(id));
            if !platform_key_service::auto_provisionable_with_grants(
                &candidate, provider, user_id, grants,
            ) {
                continue;
            }
        }
        candidates.push(candidate);
    }

    if candidates.is_empty() {
        return Ok(());
    }

    // Explicit configurations already passed the grant check above. Only
    // legacy connections need the provider requirement checks.
    let candidate_ids: Vec<&str> = candidates.iter().map(|s| s.id.as_str()).collect();
    let sprs: Vec<ServiceProviderRequirement> = db
        .collection::<ServiceProviderRequirement>(SERVICE_PROVIDER_REQUIREMENTS)
        .find(doc! { "service_id": { "$in": &candidate_ids } })
        .await?
        .try_collect()
        .await?;
    let has_any_spr: std::collections::HashSet<&str> =
        sprs.iter().map(|r| r.service_id.as_str()).collect();
    let has_required_spr: std::collections::HashSet<&str> = sprs
        .iter()
        .filter(|r| r.required)
        .map(|r| r.service_id.as_str())
        .collect();

    let provisionable_services: Vec<&DownstreamService> = candidates
        .iter()
        .filter(|s| {
            s.platform_key.is_some()
                || is_legacy_auto_provisionable(
                    s,
                    has_any_spr.contains(s.id.as_str()),
                    has_required_spr.contains(s.id.as_str()),
                )
        })
        .collect();

    if provisionable_services.is_empty() {
        return Ok(());
    }

    // Collect all developer_app_ids from private services to batch-check consents
    let all_app_ids: Vec<&str> = provisionable_services
        .iter()
        .filter(|s| s.visibility == "private")
        .filter_map(|s| s.developer_app_ids.as_ref())
        .flat_map(|ids| ids.iter().map(|id| id.as_str()))
        .collect();

    // Load user's consents for the referenced developer apps (if any).
    // Only non-expired consents for active OAuth clients count.
    let consented_app_ids: std::collections::HashSet<String> = if all_app_ids.is_empty() {
        std::collections::HashSet::new()
    } else {
        load_valid_app_consents(db, user_id, &all_app_ids).await?
    };

    // Build the eligible list: (service, matched_app_id)
    // - Public: always eligible, no app context
    // - Private with developer_app_ids: eligible only if user consented to >= 1 app
    // - Private without developer_app_ids: never eligible
    let eligible: Vec<(&DownstreamService, Option<&str>)> = provisionable_services
        .iter()
        .filter_map(|svc| {
            if svc.platform_key.is_some() || svc.visibility != "private" {
                // Public (or legacy without visibility) -- always eligible
                Some((*svc, None))
            } else if let Some(ref app_ids) = svc.developer_app_ids {
                // Private with developer_app_ids -- find first consented app
                let matched = app_ids
                    .iter()
                    .find(|id| consented_app_ids.contains(id.as_str()));
                matched.map(|app_id| (*svc, Some(app_id.as_str())))
            } else {
                // Private without developer_app_ids -- skip
                None
            }
        })
        .collect();

    if eligible.is_empty() {
        return Ok(());
    }

    // Active connections and user-disabled connections block auto-provisioning.
    // Delete leaves an inactive tombstone without an endpoint; only those
    // non-auto rows may be replaced. Keep disabled rows enableable on their slug.
    let catalog_ids: Vec<&str> = eligible.iter().map(|(s, _)| s.id.as_str()).collect();
    #[derive(serde::Deserialize)]
    struct ExistingConnection {
        catalog_service_id: Option<String>,
        endpoint_id: String,
        is_active: bool,
        source: Option<String>,
    }
    let existing: Vec<ExistingConnection> = crate::services::service_history::collection::<
        ExistingConnection,
    >(db, crate::models::user_service::COLLECTION_NAME)
    .find(doc! {
        "user_id": user_id,
        "catalog_service_id": { "$in": &catalog_ids },
    })
    .projection(
        doc! { "_id":0, "catalog_service_id":1, "endpoint_id":1, "is_active":1, "source":1 },
    )
    .await?
    .try_collect()
    .await?;

    let inactive_endpoint_ids: Vec<&str> = existing
        .iter()
        .filter(|s| !s.is_active && s.source.as_deref() != Some(AUTO_PROVISION_SOURCE))
        .map(|s| s.endpoint_id.as_str())
        .collect();
    let retained_endpoint_ids: HashSet<String> = if inactive_endpoint_ids.is_empty() {
        HashSet::new()
    } else {
        db.collection::<UserEndpoint>(crate::models::user_endpoint::COLLECTION_NAME)
            .distinct("_id", doc! { "_id": { "$in": inactive_endpoint_ids } })
            .await?
            .into_iter()
            .filter_map(|id| id.as_str().map(str::to_owned))
            .collect()
    };

    let existing_catalog_ids: std::collections::HashSet<&str> = existing
        .iter()
        .filter(|s| {
            s.is_active
                || (s.source.as_deref() != Some(AUTO_PROVISION_SOURCE)
                    && retained_endpoint_ids.contains(&s.endpoint_id))
        })
        .filter_map(|s| s.catalog_service_id.as_deref())
        .collect();

    for (svc, source_app_id) in &eligible {
        if existing_catalog_ids.contains(svc.id.as_str()) {
            continue;
        }

        let unique_slug = match resolve_unique_slug(
            db,
            user_id,
            &svc.slug,
            SlugCollisionStrategy::AutoDisambiguate,
        )
        .await
        {
            Ok(slug) => slug,
            Err(e) => {
                tracing::warn!(
                    service = %svc.slug,
                    error = %e,
                    "Failed to resolve slug for auto-provision"
                );
                continue;
            }
        };

        let endpoint = match user_endpoint_service::create_endpoint(
            db,
            user_id,
            &svc.name,
            &svc.base_url,
            Some(&svc.id),
            svc.openapi_spec_url.as_deref(),
        )
        .await
        {
            Ok(ep) => ep,
            Err(e) => {
                tracing::warn!(
                    service = %svc.slug,
                    error = %e,
                    "Failed to create endpoint for auto-provision"
                );
                continue;
            }
        };

        let source_id = auto_provision_source_id(user_id, &svc.id);
        let catalog_identity = identity_config_from_downstream_service(svc);
        let platform_auth = if svc.platform_key.is_some()
            && !platform_key_service::no_auth_platform_ai_service(svc)
        {
            Some(platform_key_service::effective_auth(db, svc).await?)
        } else {
            None
        };
        let (auth_method, auth_key_name) = platform_auth
            .as_ref()
            .map(|(method, key)| (method.as_str(), key.as_str()))
            .unwrap_or_else(|| auto_provision_auth_snapshot(svc));
        // Auto-provision uses server transport (node_id = None) and creates
        // the service directly under its eligible personal or org owner.
        match user_service_service::create_user_service(
            db,
            user_id,
            user_id,
            &unique_slug,
            &endpoint.id,
            None, // platform-managed services do not have a user API key
            auth_method,
            auth_key_name,
            Some(&svc.id),
            None,
            0,
            "http",
            SshAuthMode::ProxyOnly,
            Some(AUTO_PROVISION_SOURCE),
            Some(&source_id),
            *source_app_id,
            &catalog_identity,
            None,
            false,
        )
        .await
        {
            Ok(service) => {
                if platform_auth.is_some() {
                    crate::services::service_history::collection::<UserService>(
                        db,
                        crate::models::user_service::COLLECTION_NAME,
                    )
                    .update_one(
                        doc! { "_id": &service.id },
                        doc! { "$set": { "credential_binding": "platform" } },
                    )
                    .await?;
                }
            }
            Err(AppError::Conflict(_)) => {
                cleanup_auto_provision_endpoint(db, user_id, &endpoint.id).await;
            }
            Err(AppError::DatabaseError(error)) if is_duplicate_key_error(&error) => {
                cleanup_auto_provision_endpoint(db, user_id, &endpoint.id).await;
            }
            Err(e) => {
                cleanup_auto_provision_endpoint(db, user_id, &endpoint.id).await;
                tracing::warn!(
                    service = %svc.slug,
                    error = %e,
                    "Failed to create user service for auto-provision"
                );
            }
        }
    }

    Ok(())
}

/// Load valid (non-expired, active-client) app consents for a user.
/// Shared between the provisioning pipeline and reconciliation.
pub async fn load_valid_app_consents(
    db: &mongodb::Database,
    user_id: &str,
    app_ids: &[&str],
) -> AppResult<std::collections::HashSet<String>> {
    use crate::models::consent::{COLLECTION_NAME as CONSENTS, Consent};
    use crate::models::oauth_client::{COLLECTION_NAME as OAUTH_CLIENTS, OauthClient};

    if app_ids.is_empty() {
        return Ok(std::collections::HashSet::new());
    }

    // Filter to only active OAuth clients
    let active_clients: Vec<OauthClient> = db
        .collection::<OauthClient>(OAUTH_CLIENTS)
        .find(doc! {
            "_id": { "$in": app_ids },
            "is_active": true,
        })
        .await?
        .try_collect()
        .await?;
    let active_app_ids: Vec<&str> = active_clients.iter().map(|c| c.id.as_str()).collect();

    if active_app_ids.is_empty() {
        return Ok(std::collections::HashSet::new());
    }

    // Filter consents: non-expired (null or future) for active apps
    let now_bson = bson::DateTime::from_chrono(chrono::Utc::now());
    let consents: Vec<Consent> = db
        .collection::<Consent>(CONSENTS)
        .find(doc! {
            "user_id": user_id,
            "client_id": { "$in": &active_app_ids },
            "$or": [
                { "expires_at": { "$exists": false } },
                { "expires_at": bson::Bson::Null },
                { "expires_at": { "$gt": now_bson } },
            ],
        })
        .await?
        .try_collect()
        .await?;
    Ok(consents.into_iter().map(|c| c.client_id).collect())
}

/// Delete stale auto-provisioned UserServices that the user is no longer
/// eligible for. Fully self-contained: loads the user's
/// auto-provisioned services, their catalog entries, SPRs, and consents,
/// then applies the complete auto-provision eligibility predicate.
///
/// A service is stale if its catalog entry:
/// - No longer exists or is inactive
/// - No longer satisfies the auto-provision predicate (auth_method changed,
///   gained a required SPR for a no-auth row or any SPR for a legacy master row,
///   changed to SSH, changed category, now requires user credential, etc.)
/// - Is now private without `developer_app_ids`
/// - Is now private with `developer_app_ids` but the user has no valid consent
async fn reconcile_stale_auto_provisions(
    db: &mongodb::Database,
    user_id: &str,
    grants: &OwnerGrants,
    providers: &HashMap<String, ProviderConfig>,
) {
    use crate::models::service_provider_requirement::{
        COLLECTION_NAME as SERVICE_PROVIDER_REQUIREMENTS, ServiceProviderRequirement,
    };

    // Include inactive automatic rows so reconciliation releases their source IDs.
    let auto_services: Vec<crate::models::user_service::UserService> = match crate::services::service_history::collection::<crate::models::user_service::UserService>(db, crate::models::user_service::COLLECTION_NAME)
        .find(doc! {
            "user_id": user_id,
            "source": AUTO_PROVISION_SOURCE,
        })
        .await
    {
        Ok(cursor) => match cursor.try_collect().await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "reconcile: failed to load auto-provisioned services");
                return;
            }
        },
        Err(e) => {
            tracing::warn!(error = %e, "reconcile: failed to query auto-provisioned services");
            return;
        }
    };

    if auto_services.is_empty() {
        return;
    }

    // Batch-load catalog entries
    let catalog_ids: Vec<&str> = auto_services
        .iter()
        .filter_map(|s| s.catalog_service_id.as_deref())
        .collect();
    let catalog_map: std::collections::HashMap<String, DownstreamService> =
        if catalog_ids.is_empty() {
            std::collections::HashMap::new()
        } else {
            match db
                .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .find(doc! { "_id": { "$in": &catalog_ids } })
                .await
            {
                Ok(cursor) => match cursor.try_collect::<Vec<_>>().await {
                    Ok(svcs) => svcs.into_iter().map(|s| (s.id.clone(), s)).collect(),
                    Err(e) => {
                        tracing::warn!(error = %e, "reconcile: failed to load catalog services");
                        return;
                    }
                },
                Err(e) => {
                    tracing::warn!(error = %e, "reconcile: failed to query catalog services");
                    return;
                }
            }
        };

    // Load SPRs for the catalog entries to check the auto-provision predicate.
    let sprs: Vec<ServiceProviderRequirement> = if catalog_ids.is_empty() {
        Vec::new()
    } else {
        match db
            .collection::<ServiceProviderRequirement>(SERVICE_PROVIDER_REQUIREMENTS)
            .find(doc! { "service_id": { "$in": &catalog_ids } })
            .await
        {
            Ok(cursor) => match cursor
                .try_collect::<Vec<ServiceProviderRequirement>>()
                .await
            {
                Ok(sprs) => sprs,
                Err(e) => {
                    tracing::warn!(error = %e, "reconcile: failed to load SPRs");
                    return;
                }
            },
            Err(e) => {
                tracing::warn!(error = %e, "reconcile: failed to query SPRs");
                return;
            }
        }
    };
    let has_any_spr: std::collections::HashSet<&str> =
        sprs.iter().map(|r| r.service_id.as_str()).collect();
    let has_required_spr: std::collections::HashSet<&str> = sprs
        .iter()
        .filter(|r| r.required)
        .map(|r| r.service_id.as_str())
        .collect();

    // Collect all developer_app_ids from private catalog entries to load consents
    let all_app_ids: Vec<&str> = catalog_map
        .values()
        .filter(|ds| ds.visibility == "private")
        .filter_map(|ds| ds.developer_app_ids.as_ref())
        .flat_map(|ids| ids.iter().map(|id| id.as_str()))
        .collect();

    let consented_app_ids = match load_valid_app_consents(db, user_id, &all_app_ids).await {
        Ok(set) => set,
        Err(e) => {
            tracing::warn!(error = %e, "reconcile: failed to load consents");
            return;
        }
    };

    let platform_valid: HashSet<&str> = catalog_map
        .values()
        .filter(|catalog| {
            platform_key_service::auto_provisionable_with_grants(
                catalog,
                catalog
                    .provider_config_id
                    .as_ref()
                    .and_then(|id| providers.get(id)),
                user_id,
                grants,
            )
        })
        .map(|catalog| catalog.id.as_str())
        .collect();

    // Determine which auto-provisioned services are now stale.
    // A service is valid only if its catalog entry still satisfies the full
    // auto-provision predicate AND the visibility/consent rules.
    let stale: Vec<&crate::models::user_service::UserService> = auto_services
        .iter()
        .filter(|us| {
            // Inactive automatic rows must release the unique source identity
            // before a replacement can be created, even if the grant is valid.
            if !us.is_active {
                return true;
            }
            let catalog = us
                .catalog_service_id
                .as_deref()
                .and_then(|id| catalog_map.get(id));

            match catalog {
                None => true, // catalog entry deleted
                Some(ds) => {
                    if ds.platform_key.is_some() {
                        return !platform_valid.contains(ds.id.as_str());
                    }
                    if !is_legacy_auto_provisionable(
                        ds,
                        has_any_spr.contains(ds.id.as_str()),
                        has_required_spr.contains(ds.id.as_str()),
                    ) {
                        return true; // catalog changed -- stale
                    }

                    let (auth_method, auth_key_name) = auto_provision_auth_snapshot(ds);
                    if us.auth_method != auth_method || us.auth_key_name != auth_key_name {
                        return true; // auth snapshot changed -- recreate
                    }

                    // Check visibility/consent rules
                    if ds.visibility == "private" {
                        match ds.developer_app_ids.as_ref() {
                            Some(app_ids) if !app_ids.is_empty() => {
                                // Stale if no consent matches
                                !app_ids
                                    .iter()
                                    .any(|id| consented_app_ids.contains(id.as_str()))
                            }
                            _ => true, // private without app_ids -- stale
                        }
                    } else {
                        false // public + truly-no-auth -- still valid
                    }
                }
            }
        })
        .collect();

    if stale.is_empty() {
        return;
    }

    let stale_service_ids: Vec<&str> = stale.iter().map(|us| us.id.as_str()).collect();
    let stale_endpoint_ids: Vec<&str> = stale.iter().map(|us| us.endpoint_id.as_str()).collect();

    // Delete stale UserService rows (not deactivate). Deletion lets the
    // provisioning path re-create the service when the user becomes
    // eligible again (e.g., re-consents to a developer app). Deactivation
    // would retain the unique (source, source_id) and block recreation.
    //
    // Note: users cannot deactivate auto-connected services themselves --
    // DELETE /keys/:id and PUT /keys/:id both reject auto-connected rows.
    // So all inactive auto-provisioned rows are from reconciliation, and
    // deleting here is always correct.
    match crate::services::service_history::collection::<crate::models::user_service::UserService>(
        db,
        crate::models::user_service::COLLECTION_NAME,
    )
    .delete_many(doc! { "_id": { "$in": &stale_service_ids } })
    .await
    {
        Ok(result) => {
            if result.deleted_count > 0 {
                tracing::info!(
                    user_id = %user_id,
                    count = result.deleted_count,
                    "Deleted stale auto-provisioned services"
                );
            }
        }
        Err(e) => {
            tracing::warn!(
                user_id = %user_id,
                count = stale_service_ids.len(),
                error = %e,
                "Failed to delete stale auto-provisioned services"
            );
            return; // don't clean up endpoints if services weren't deleted
        }
    }

    // Clean up orphaned auto-provisioned endpoints. Only delete endpoints
    // that are not referenced by any remaining UserService.
    if !stale_endpoint_ids.is_empty() {
        // Find which of these endpoints are still referenced by other services
        let still_referenced: std::collections::HashSet<String> =
            match crate::services::service_history::collection::<
                crate::models::user_service::UserService,
            >(db, crate::models::user_service::COLLECTION_NAME)
            .find(doc! {
                "user_id": user_id,
                "endpoint_id": { "$in": &stale_endpoint_ids },
            })
            .await
            {
                Ok(cursor) => match cursor
                    .try_collect::<Vec<crate::models::user_service::UserService>>()
                    .await
                {
                    Ok(svcs) => svcs.into_iter().map(|s| s.endpoint_id).collect(),
                    Err(_) => return,
                },
                Err(_) => return,
            };

        let orphaned: Vec<&str> = stale_endpoint_ids
            .iter()
            .filter(|id| !still_referenced.contains(**id))
            .copied()
            .collect();

        if !orphaned.is_empty() {
            let _ = crate::services::service_history::collection::<mongodb::bson::Document>(
                db,
                crate::models::user_endpoint::COLLECTION_NAME,
            )
            .delete_many(doc! {
                "_id": { "$in": &orphaned },
                "user_id": user_id,
            })
            .await;
        }
    }
}

/// GET /api/v1/keys -- list all keys (personal + org-inherited) as combined views.
///
/// Each returned `KeyView` carries a `credential_source` tag matching the
/// `/user-services` endpoint. Org-inherited services appear after the user's
/// personal ones, grouped per org. Viewer-role org services are returned with
/// `credential_source.allowed = false` so the frontend can render them as
/// read-only.
pub async fn list_keys(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    providers: &HashMap<String, ProviderConfig>,
) -> AppResult<Vec<KeyView>> {
    // Reconciliation and rendering share the request's ACL/provider snapshot.
    // The handler also reuses providers to render revocation capabilities.
    let grants = OwnerGrants::load_for_listing(db, user_id).await?;
    list_keys_with_grants(db, encryption_keys, user_id, &grants, providers).await
}

pub async fn list_keys_with_grants(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    grants: &OwnerGrants,
    providers: &HashMap<String, ProviderConfig>,
) -> AppResult<Vec<KeyView>> {
    auto_provision_with_grants(db, user_id, grants, providers).await?;
    list_keys_read_only_with_grants(db, encryption_keys, user_id, grants, providers).await
}

/// Existing inventory only: shares the request grants without provisioning or reconciliation.
pub async fn list_keys_read_only_with_grants(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    grants: &OwnerGrants,
    providers: &HashMap<String, ProviderConfig>,
) -> AppResult<Vec<KeyView>> {
    list_keys_read_only_with_tool_bindings(db, encryption_keys, user_id, grants, providers, false)
        .await
        .map(|(views, _)| views)
}

#[derive(Default)]
pub(crate) struct KeyDiscoveryRows {
    pub services: Vec<UserService>,
    pub endpoints: Vec<UserEndpoint>,
    pub credentials: Vec<UserApiKey>,
    pub catalogs: Vec<DownstreamService>,
}

pub(crate) async fn list_keys_read_only_with_tool_bindings(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    grants: &OwnerGrants,
    providers: &HashMap<String, ProviderConfig>,
    include_tool_bindings: bool,
) -> AppResult<(Vec<KeyView>, KeyDiscoveryRows)> {
    // Disabled services are included here and nowhere else: `/keys` is the
    // management surface that owns the Enable control, so a paused row has to
    // stay visible for the pause to be reversible. Each `KeyView` carries
    // `is_active` for the UI to badge them. Enforcement consumers keep using
    // the active-only `list_user_services_with_sources`.
    let mut tagged = user_service_service::list_user_services_with_sources_including_disabled(
        db,
        user_id,
        grants.memberships(),
    )
    .await?;
    if tagged.is_empty() {
        return Ok((vec![], KeyDiscoveryRows::default()));
    }

    // Batch-load endpoints. Endpoints are looked up by `_id` only, so personal
    // and org-owned endpoints can be fetched in the same query.
    let endpoint_ids: Vec<&str> = tagged
        .iter()
        .map(|t| t.service.endpoint_id.as_str())
        .collect();
    let endpoints: Vec<UserEndpoint> =
        crate::services::service_history::collection::<UserEndpoint>(
            db,
            crate::models::user_endpoint::COLLECTION_NAME,
        )
        .find(doc! { "_id": { "$in": &endpoint_ids } })
        .await?
        .try_collect()
        .await?;
    let ep_map: HashMap<&str, &UserEndpoint> =
        endpoints.iter().map(|e| (e.id.as_str(), e)).collect();

    // Batch-load api keys (only for services that have one).
    let api_key_ids: Vec<&str> = tagged
        .iter()
        .filter_map(|t| t.service.api_key_id.as_deref())
        .collect();
    let api_keys: Vec<UserApiKey> = if api_key_ids.is_empty() {
        vec![]
    } else {
        crate::services::service_history::collection::<UserApiKey>(
            db,
            crate::models::user_api_key::COLLECTION_NAME,
        )
        .find(doc! { "_id": { "$in": &api_key_ids } })
        .await?
        .try_collect()
        .await?
    };
    let ak_map: HashMap<&str, &UserApiKey> = api_keys.iter().map(|k| (k.id.as_str(), k)).collect();
    let app_sources =
        super::oauth_app_source::load(db, &api_keys.iter().collect::<Vec<_>>()).await?;

    // Batch-load catalog services (for names + SSH config).
    let catalog_ids: Vec<&str> = tagged
        .iter()
        .filter_map(|t| t.service.catalog_service_id.as_deref())
        .collect();
    let catalog_services: Vec<DownstreamService> = if catalog_ids.is_empty() {
        vec![]
    } else {
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find(doc! { "_id": { "$in": &catalog_ids } })
            .await?
            .try_collect()
            .await?
    };
    let cat_map: HashMap<&str, &DownstreamService> = catalog_services
        .iter()
        .map(|s| (s.id.as_str(), s))
        .collect();

    tagged.retain(|item| {
        let active = item
            .service
            .catalog_service_id
            .as_deref()
            .and_then(|id| cat_map.get(id))
            .is_some_and(|catalog| catalog.is_active);
        user_service_service::visible_in_inventory(&item.service, active)
    });

    // Batch-load developer app names (for auto-provisioned services from apps).
    let source_app_ids: Vec<&str> = tagged
        .iter()
        .filter_map(|t| t.service.source_app_id.as_deref())
        .collect();
    let app_name_map: HashMap<String, String> = if source_app_ids.is_empty() {
        HashMap::new()
    } else {
        use crate::models::oauth_client::{COLLECTION_NAME as OAUTH_CLIENTS, OauthClient};
        let apps: Vec<OauthClient> = db
            .collection::<OauthClient>(OAUTH_CLIENTS)
            .find(doc! { "_id": { "$in": &source_app_ids } })
            .await?
            .try_collect()
            .await?;
        apps.into_iter().map(|a| (a.id, a.client_name)).collect()
    };

    let mut displayed_headers = HashMap::new();
    for item in &tagged {
        let svc = &item.service;
        displayed_headers.insert(
            svc.id.clone(),
            super::default_header_service::management(
                Some(encryption_keys),
                crate::models::user_service::COLLECTION_NAME,
                &svc.id,
                &svc.user_id,
                svc.default_request_headers.as_deref(),
            )
            .await?,
        );
    }
    let mut services = Vec::with_capacity(tagged.len());
    let mut views: Vec<KeyView> = tagged
        .into_iter()
        .filter_map(|t| {
            if !include_tool_bindings
                && t.service
                    .catalog_service_id
                    .as_deref()
                    .and_then(|id| cat_map.get(id))
                    .is_some_and(|catalog| {
                        catalog.offering_kind
                            == crate::models::downstream_service::OfferingKind::Tool
                    })
                && super::platform_key_service::binding(&t.service) == "platform"
            {
                return None;
            }
            let ep = ep_map.get(t.service.endpoint_id.as_str())?;
            let ak = t
                .service
                .api_key_id
                .as_deref()
                .and_then(|id| ak_map.get(id).copied());
            let view = build_key_view(&t.service, ep, ak, &cat_map, &app_name_map, t.source);
            services.push(t.service);
            Some(view)
        })
        .collect();

    // Enrich views with the (non-secret) BYO Custom App client_id where
    // present. Sequential await is fine — N is bounded by the user's
    // key count and decrypt is fast.
    for view in views.iter_mut() {
        view.default_request_headers = displayed_headers.remove(&view.id).flatten();
        view.oauth_app_source = view
            .api_key_id
            .as_ref()
            .and_then(|id| app_sources.get(id))
            .map(|source| source.as_str().to_owned());
        if let Some(catalog) = view
            .catalog_service_id
            .as_deref()
            .and_then(|id| cat_map.get(id))
        {
            let owner = ep_map
                .get(view.endpoint_id.as_str())
                .map(|ep| ep.user_id.as_str())
                .unwrap_or(user_id);
            view.catalog_icon_url = super::catalog_service::catalog_icon_url(
                catalog,
                catalog
                    .provider_config_id
                    .as_ref()
                    .and_then(|id| providers.get(id)),
            );
            view.platform_key_available = platform_key_service::available_with_grants(
                catalog,
                catalog
                    .provider_config_id
                    .as_ref()
                    .and_then(|id| providers.get(id)),
                owner,
                grants,
            );
            view.inference = super::inference_service::view(
                catalog,
                catalog
                    .provider_config_id
                    .as_ref()
                    .and_then(|id| providers.get(id))
                    .map(|p| p.slug.as_str()),
                view.platform_key_available,
            );
        }
        let key = view
            .api_key_id
            .as_deref()
            .and_then(|id| ak_map.get(id).copied());
        enrich_view_with_oauth_client_id(encryption_keys, view, key).await;
    }

    Ok((
        views,
        KeyDiscoveryRows {
            services,
            endpoints,
            credentials: api_keys,
            catalogs: catalog_services,
        },
    ))
}

/// GET /api/v1/keys/:id -- get single combined view.
pub async fn get_key(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    service_id: &str,
) -> AppResult<KeyView> {
    let svc = user_service_service::get_user_service(db, user_id, service_id).await?;
    let ep = user_endpoint_service::get_endpoint(db, user_id, &svc.endpoint_id).await?;
    let ak = if let Some(ref ak_id) = svc.api_key_id {
        user_api_key_service::find_api_key(db, user_id, ak_id).await?
    } else {
        None
    };

    // Load catalog service if applicable (for name + SSH config)
    let catalog_ds = if let Some(ref csid) = svc.catalog_service_id {
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "_id": csid })
            .await?
    } else {
        None
    };

    let cat_map: HashMap<&str, &DownstreamService> = svc
        .catalog_service_id
        .as_deref()
        .zip(catalog_ds.as_ref())
        .into_iter()
        .collect();

    // Load developer app name if this service was app-provisioned
    let app_name_map: HashMap<String, String> = if let Some(ref app_id) = svc.source_app_id {
        use crate::models::oauth_client::{COLLECTION_NAME as OAUTH_CLIENTS, OauthClient};
        if let Some(app) = db
            .collection::<OauthClient>(OAUTH_CLIENTS)
            .find_one(doc! { "_id": app_id })
            .await?
        {
            [(app.id, app.client_name)].into_iter().collect()
        } else {
            HashMap::new()
        }
    } else {
        HashMap::new()
    };

    // get_key returns the personal view by default. The handler is responsible
    // for tagging the response with the actual credential_source when the
    // request was authenticated as an org member -- see resolve_key_read_owner
    // in handlers/keys.rs.
    let mut view = build_key_view(
        &svc,
        &ep,
        ak.as_ref(),
        &cat_map,
        &app_name_map,
        user_service_service::CredentialSource::Personal,
    );

    let app_sources = super::oauth_app_source::load(db, &ak.iter().collect::<Vec<_>>()).await?;
    view.oauth_app_source = view
        .api_key_id
        .as_ref()
        .and_then(|id| app_sources.get(id))
        .map(|source| source.as_str().to_owned());

    if let Some(catalog) = catalog_ds.as_ref() {
        let provider = if let Some(id) = &catalog.provider_config_id {
            db.collection::<ProviderConfig>(crate::models::provider_config::COLLECTION_NAME)
                .find_one(doc! {"_id": id})
                .await?
        } else {
            None
        };
        view.catalog_icon_url =
            super::catalog_service::catalog_icon_url(catalog, provider.as_ref());
        view.platform_key_available = super::platform_key_service::available_with_provider(
            db,
            catalog,
            provider.as_ref(),
            user_id,
        )
        .await?;
        view.inference = super::inference_service::view(
            catalog,
            provider.as_ref().map(|p| p.slug.as_str()),
            view.platform_key_available,
        );
    }

    view.default_request_headers = super::default_header_service::management(
        Some(encryption_keys),
        crate::models::user_service::COLLECTION_NAME,
        &svc.id,
        &svc.user_id,
        svc.default_request_headers.as_deref(),
    )
    .await?;
    enrich_view_with_oauth_client_id(encryption_keys, &mut view, ak.as_ref()).await;

    Ok(view)
}

pub async fn reconcile_provider_key_for_service_routing(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    service_id: &str,
) -> AppResult<()> {
    let service = user_service_service::get_user_service(db, user_id, service_id).await?;

    // No-auth auto-connected services have no api key to reconcile
    let Some(ref ak_id) = service.api_key_id else {
        return Ok(());
    };
    let api_key = user_api_key_service::get_api_key(db, user_id, ak_id).await?;

    if service.node_id.is_some() {
        // Preserve a user-supplied server credential (NyxID#418 server-
        // held model). Routing is governed by `UserService.node_id` —
        // MCP's `classify_credential` treats node-routed services as
        // "node or nothing" regardless of the underlying
        // `credential_type`, so keeping the encrypted blob here is safe
        // and serves two purposes: (1) if a fire-and-forget WS push
        // failed to reach the node, the server still has the credential
        // for a retry on the next `PUT /keys` call; (2) rotation via
        // `update_api_key` works because the record stays on a direct
        // credential_type. Records that had no server credential to
        // begin with (e.g., created via `{node_id, auth_method: bearer}`
        // without a `credential`) still flip to `node_managed` so the
        // node agent remains the sole source of truth for those.
        //
        // Provider-backed keys (`provider_config_id.is_some()`) are an
        // important exception: `sync_provider_token_to_api_keys` and
        // `push_oauth_credential_to_nodes` walk provider-linked keys by
        // `credential_type != "node_managed"` on every OAuth refresh
        // and push the refreshed token to any node-routed services
        // using them. Leaving them as `oauth2` / `api_key` after a node
        // bind would let those refreshes copy provider secrets onto
        // the node, bypassing the "node-routed provider services must
        // be authorized on the node agent" contract. Flip them to
        // `node_managed` regardless of the server credential state so
        // the provider-refresh path filters them out. Twenty-seventh-
        // round Codex P1.
        let provider_backed = api_key.provider_config_id.is_some();
        if provider_backed || !user_api_key_service::has_server_credential(&api_key) {
            user_api_key_service::activate_node_managed_api_key(db, user_id, &api_key.id).await?;
        }
        return Ok(());
    }

    if user_api_key_service::has_server_credential(&api_key) || service.auth_method == "none" {
        return Ok(());
    }

    let provider = if let Some(provider_config_id) = api_key.provider_config_id.as_deref() {
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .find_one(doc! { "_id": provider_config_id })
            .await?
    } else {
        None
    };
    let Some(direct_credential_type) =
        direct_credential_type_for_service(&api_key, &service, provider.as_ref())
    else {
        return Ok(());
    };

    if let Some(provider_config_id) = api_key.provider_config_id.as_deref()
        && find_existing_provider_token(db, user_id, provider_config_id)
            .await?
            .is_some()
    {
        user_api_key_service::mark_provider_connection_pending(
            db,
            user_id,
            &api_key.id,
            direct_credential_type,
        )
        .await?;
        user_api_key_service::sync_provider_token_to_api_keys(
            db,
            encryption_keys,
            user_id,
            provider_config_id,
        )
        .await?;
        return Ok(());
    }

    user_api_key_service::mark_provider_connection_pending(
        db,
        user_id,
        &api_key.id,
        direct_credential_type,
    )
    .await
}

/// What PUT /keys should do with the credential / auth_method fields on a
/// given service. Derived purely from the (current service state, new field
/// values) pair so the decision logic is unit-testable without a database.
///
/// Closes NyxID#419: a service POSTed with `auth_method: "none"` could not
/// be upgraded to bearer/basic via PUT, because `reconcile_provider_key_
/// for_service_routing` short-circuits when `api_key_id` is missing and
/// `update_user_service` refuses to flip `auth_method` away from `"none"`
/// under the same condition. Both short-circuits are correct for the
/// "no api_key yet" state — the fix is to provision one first.
#[derive(PartialEq, Eq)]
pub(crate) enum UpdateCredentialAction<'a> {
    /// Nothing to do — service already in the target state, or caller
    /// didn't touch credential/auth_method.
    Nothing,
    /// Provision a new `UserApiKey` with this credential_type and
    /// credential value, then link it to the service.
    Provision {
        credential_type: &'static str,
        credential: &'a str,
    },
    /// Rotate the credential on the existing `UserApiKey` via
    /// `update_api_key` (direct credential types: bearer, basic, api_key,
    /// oauth2).
    Rotate { credential: &'a str },
    /// Existing `UserApiKey` is `node_managed`; caller is supplying a new
    /// credential to be stored server-side. Transition the record to
    /// `credential_type` and store the encrypted credential. Bypasses
    /// `update_api_key`'s node_managed rejection because this transition
    /// is an explicit opt-in to the NyxID#418 server-held model.
    Promote {
        credential_type: &'static str,
        credential: &'a str,
    },
    /// Caller's inputs are inconsistent — reject up front instead of
    /// letting the service-layer guards return a misleading error.
    Reject(&'static str),
}

impl std::fmt::Debug for UpdateCredentialAction<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Nothing => f.write_str("Nothing"),
            Self::Reject(reason) => f.debug_tuple("Reject").field(reason).finish(),
            Self::Provision {
                credential_type, ..
            } => f
                .debug_struct("Provision")
                .field("credential_type", credential_type)
                .field("credential", &"[REDACTED]")
                .finish(),
            Self::Rotate { .. } => f.write_str("Rotate { credential: [REDACTED] }"),
            Self::Promote {
                credential_type, ..
            } => f
                .debug_struct("Promote")
                .field("credential_type", credential_type)
                .field("credential", &"[REDACTED]")
                .finish(),
        }
    }
}

/// Pure decision: classify what a PUT /keys request intends with respect
/// to credential state. The caller passes the current service's
/// `(auth_method, api_key_id, credential_type)` plus the optional new
/// values coming in from the request body; the enum tells the handler
/// whether to provision a new `UserApiKey`, rotate an existing one,
/// promote a node_managed record to hold a server credential, or pass
/// through. `current_credential_type` is `None` when the service has no
/// linked `UserApiKey` yet.
pub(crate) fn classify_update_credential_action<'a>(
    current_auth_method: &str,
    current_has_api_key: bool,
    current_credential_type: Option<&str>,
    new_auth_method: Option<&str>,
    new_credential: Option<&'a str>,
    effective_node_id_is_set: bool,
) -> UpdateCredentialAction<'a> {
    // Reject an explicit empty-string credential. The previous behavior
    // collapsed `Some("")` to `None`, which made blank rotations look
    // successful (no-op) and could even provision a `node_managed`
    // placeholder on upgrades from `auth_method: "none"` + `node_id`
    // without any real secret. `update_api_key` already rejects empty
    // values, but the classifier silenced them before they got that
    // far. Surface a clear rejection so UIs / automation that submit a
    // blank field don't get a 200 while the old credential stays in
    // effect (twenty-second-round Codex P2).
    if new_credential.is_some_and(|c| c.is_empty()) {
        return UpdateCredentialAction::Reject(
            "Credential must not be empty. Omit the field to leave the stored value \
             unchanged, or send a non-empty value to rotate it.",
        );
    }
    let credential = new_credential.filter(|c| !c.is_empty());
    let effective_auth_method = new_auth_method.unwrap_or(current_auth_method);
    let wants_credential_auth = effective_auth_method != "none";

    // Fast path: service already has a credential record.
    if current_has_api_key {
        return match credential {
            Some(value) => {
                // Services whose effective auth_method is "none" skip
                // credential injection entirely at proxy time, so a write
                // here would persist an unusable secret. Reject up front
                // (second Codex review P2) — a service that has a leftover
                // api_key_id after being downgraded to `auth_method: none`
                // must be re-upgraded before it can accept new credentials.
                if !wants_credential_auth {
                    return UpdateCredentialAction::Reject(
                        "Cannot store a credential while auth_method is 'none'. \
                         Set auth_method to bearer/basic/header/query first.",
                    );
                }
                // Node-managed records can't be rotated via `update_api_key`
                // (it refuses by design). Promote them to a direct type so
                // the server owns the credential going forward (NyxID#418).
                if current_credential_type == Some("node_managed") {
                    let target_type = match effective_auth_method {
                        "bearer" => "bearer",
                        "basic" => "basic",
                        _ => "api_key",
                    };
                    UpdateCredentialAction::Promote {
                        credential_type: target_type,
                        credential: value,
                    }
                } else {
                    UpdateCredentialAction::Rotate { credential: value }
                }
            }
            None => UpdateCredentialAction::Nothing,
        };
    }

    // Service has no api_key. Four sub-cases from here:
    // (a) caller isn't adding auth or credential — nothing to do
    // (b) caller set a credential while keeping auth_method=none — reject
    // (c) caller set auth_method != none without credential + no node — reject
    // (d) caller is upgrading: provision
    if !wants_credential_auth {
        return match credential {
            None => UpdateCredentialAction::Nothing,
            Some(_) => UpdateCredentialAction::Reject(
                "Cannot store a credential while auth_method is 'none'. \
                 Set auth_method to bearer/basic/header/query to enable credential storage.",
            ),
        };
    }

    // Direct (non-node) routing: credential is mandatory.
    if credential.is_none() && !effective_node_id_is_set {
        return UpdateCredentialAction::Reject(
            "Credential is required when upgrading auth_method for direct routing. \
             Either supply `credential` or bind a `node_id` first so the node agent \
             can inject the credential locally.",
        );
    }

    // Provision path. Credential_type derived from auth_method so the
    // credential plane matches what the direct-routing proxy path expects.
    let credential_type = match effective_auth_method {
        "bearer" => "bearer",
        "basic" => "basic",
        _ => "api_key",
    };

    match credential {
        Some(value) => UpdateCredentialAction::Provision {
            credential_type,
            credential: value,
        },
        None => {
            // node_id is set and no credential supplied — create a node_managed
            // record. Credential flows through `nyxid node credentials add`
            // locally, same as if the service had been created with
            // auth_method=bearer + node_id + no credential in the POST body.
            UpdateCredentialAction::Provision {
                credential_type: "node_managed",
                credential: "",
            }
        }
    }
}

/// Apply the upgrade/rotation decided by `classify_update_credential_action`.
/// Creates and links a new `UserApiKey` when transitioning from
/// `auth_method: "none"` to a credential-bearing method, or rotates the
/// existing credential. Returns the api_key_id now attached to the service
/// (if any), which the caller can use to trigger a node-side credential push.
#[allow(clippy::too_many_arguments)]
pub async fn ensure_user_api_key_for_update(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    service_id: &str,
    new_auth_method: Option<&str>,
    new_credential: Option<&str>,
    new_node_id: Option<&str>,
    preferred_label: &str,
    oauth_client_credentials: OauthClientCredentialsInput<'_>,
) -> AppResult<Option<String>> {
    let service = user_service_service::get_user_service(db, user_id, service_id).await?;

    if new_auth_method.unwrap_or(&service.auth_method) == nyxid_service_adapters::ifttt::AUTH_METHOD
        && let Some(key) = new_credential
    {
        nyxid_service_adapters::ifttt::validate_credential(key)
            .map_err(|error| AppError::ValidationError(error.to_string()))?;
    }

    // Load credential_type for the classifier when an api_key is already
    // linked — the classifier needs it to distinguish node_managed from
    // direct types (promote vs rotate).
    let current_credential_type: Option<String> = if let Some(ref ak_id) = service.api_key_id {
        user_api_key_service::find_api_key(db, user_id, ak_id)
            .await?
            .map(|key| key.credential_type)
    } else {
        None
    };

    // Effective node_id after the pending update: empty-string clears,
    // Some(nid) sets, None keeps the current value. Mirrors the mapping
    // used by `update_user_service`.
    //
    // Legacy `service.node_id == Some("")` is normalized to "no node"
    // here: some rows in the wild carry the empty string instead of
    // `None`, and the rest of the PUT flow already filters those out.
    // Without this, a `PUT /keys/:id {"auth_method":"bearer"}` on such
    // a row would classify as node-routed and provision a `node_managed`
    // key, while `update_user_service` + the strict push normalize back
    // to "no node" — leaving the service direct-routed with a
    // `node_managed` credential it can't actually use (sixteenth-round
    // Codex review P2).
    let effective_node_id_is_set = match new_node_id {
        Some("") => false,
        Some(_) => true,
        None => service.node_id.as_deref().is_some_and(|n| !n.is_empty()),
    };

    // Look up catalog metadata so the upgrade path honors provider-backed
    // services: (1) preserve `provider_config_id` so the new `UserApiKey`
    // stays in sync with `sync_provider_token_to_api_keys` / OAuth refresh
    // callbacks; (2) allow "pending_auth" upgrades where the credential is
    // deferred to the provider's OAuth / device-code flow, mirroring what
    // `create_key` does on POST. Seventh-round Codex review P2.
    let (catalog_service, provider_config, existing_provider_token): (
        Option<DownstreamService>,
        Option<ProviderConfig>,
        Option<UserProviderToken>,
    ) = if let Some(ref cat_id) = service.catalog_service_id {
        let ds = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "_id": cat_id })
            .await?;
        let provider = match ds.as_ref().and_then(|d| d.provider_config_id.as_deref()) {
            Some(pid) => {
                db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
                    .find_one(doc! { "_id": pid })
                    .await?
            }
            None => None,
        };
        // Multi-connection: never reuse an existing provider token when
        // upgrading a service to an OAuth2 / device-code provider — same
        // rule as `create_key`'s catalog POST path. Each upgrade-to-OAuth
        // mints a fresh `connection_id` (below) and runs the full auth
        // flow, so it authorizes its own account rather than aliasing
        // onto a sibling service's token. `api_key`-type providers keep
        // the existing reuse behavior (out of scope for multi-connection).
        let is_oauth_like = provider
            .as_ref()
            .is_some_and(|p| matches!(p.provider_type.as_str(), "oauth2" | "device_code"));
        let token = if is_oauth_like {
            None
        } else {
            match ds.as_ref().and_then(|d| d.provider_config_id.as_deref()) {
                Some(pid) => find_existing_provider_token(db, user_id, pid).await?,
                None => None,
            }
        };
        (ds, provider, token)
    } else {
        (None, None, None)
    };
    let provider_type = provider_config.as_ref().map(|p| p.provider_type.as_str());
    let deferred_auth_supported = matches!(provider_type, Some("oauth2" | "device_code"));
    let provider_supports_byo = provider_config
        .as_ref()
        .is_some_and(crate::services::user_credentials_service::supports_user_credentials);
    let provider_requires_byo = provider_config
        .as_ref()
        .is_some_and(|p| p.credential_mode == "user");

    // BYO OAuth Custom App credentials. Resolved once up front (same
    // semantics as `create_key`) so the eventual placeholder mint
    // below can attach them, and so the source-key lookup happens
    // before any side effect.
    let byo_oauth_client_creds = resolve_oauth_client_credentials_input(
        db,
        encryption_keys,
        user_id,
        &oauth_client_credentials,
        provider_supports_byo
            && provider_config
                .as_ref()
                .is_some_and(super::oauth_flow::is_public_oauth_client),
    )
    .await?;
    let byo_supplied = byo_oauth_client_creds.is_some();
    let byo_oauth_client_id = byo_oauth_client_creds.as_ref().map(|(id, _)| id.as_str());
    let byo_oauth_client_secret = byo_oauth_client_creds
        .as_ref()
        .map(|(_, secret)| secret.as_str());

    // BYO compatibility gate, mirroring the POST path. We do not need to
    // reach the placeholder mint to surface a clear error.
    if byo_supplied && !provider_supports_byo {
        return Err(AppError::BadRequest(
            "This provider does not accept user-provided OAuth client credentials".to_string(),
        ));
    }

    let mut action = classify_update_credential_action(
        &service.auth_method,
        current_credential_type.is_some(),
        current_credential_type.as_deref(),
        new_auth_method,
        new_credential,
        effective_node_id_is_set,
    );

    // Upgrade-by-rejection → deferred-auth Provision when the catalog
    // entry is backed by an OAuth / device-code provider. Matches the
    // `pending_oauth` branch inside `create_key`'s catalog path: server
    // stores a placeholder `oauth2` UserApiKey with status=pending_auth,
    // and the caller is expected to complete the provider OAuth flow
    // afterwards. The credential requirement the classifier enforces for
    // direct routing is correct for raw-secret auth methods but wrong
    // for provider-deferred flows.
    //
    // Guard: only trigger when the caller's requested `auth_method`
    // matches the catalog's declared auth_method. Without this check an
    // OAuth-backed catalog service could be PUT with `auth_method:
    // "basic"` (or any other method) and get silently upgraded via the
    // deferred branch; once authorization completes, the proxy would
    // inject the OAuth access token using the caller-supplied auth
    // method, leaving the service misconfigured. `create_key` never
    // accepts arbitrary auth-method overrides for catalog services, and
    // the PUT path shouldn't either (eighth-round Codex review P2).
    if let UpdateCredentialAction::Reject(msg) = action
        && msg.starts_with("Credential is required")
        && deferred_auth_supported
        && let Some(ref cat) = catalog_service
        && new_auth_method.is_some_and(|am| {
            am == cat.auth_method
                || (crate::services::platform_key_service::binding(&service) == "platform"
                    && am == service.auth_method)
        })
    {
        action = UpdateCredentialAction::Provision {
            credential_type: "oauth2",
            credential: "",
        };
    }

    match action {
        UpdateCredentialAction::Nothing => Ok(service.api_key_id.clone()),
        UpdateCredentialAction::Reject(msg) => Err(AppError::BadRequest(msg.to_string())),
        UpdateCredentialAction::Rotate { credential } => {
            let ak_id = service
                .api_key_id
                .as_deref()
                .expect("Rotate requires an existing api_key");
            user_api_key_service::update_api_key(
                db,
                encryption_keys,
                user_id,
                ak_id,
                None,
                Some(credential),
            )
            .await?;
            Ok(service.api_key_id.clone())
        }
        UpdateCredentialAction::Promote {
            credential_type,
            credential,
        } => {
            let ak_id = service
                .api_key_id
                .as_deref()
                .expect("Promote requires an existing api_key");
            user_api_key_service::promote_node_managed_api_key(
                db,
                encryption_keys,
                user_id,
                ak_id,
                credential_type,
                credential,
            )
            .await?;
            Ok(service.api_key_id.clone())
        }
        UpdateCredentialAction::Provision {
            credential_type,
            credential,
        } => {
            // Use the caller-supplied label (current display label of the
            // service — either `UserEndpoint.label` on a previously no-auth
            // service, or the explicit `label` from this same PUT). Seeding
            // with `service.slug` here would silently rename the service in
            // GET responses because `build_key_view` prefers
            // `api_key.label` over `endpoint.label`. Falls back to the slug
            // when the caller passed an empty string.
            let trimmed_label = preferred_label.trim();
            let label = if trimmed_label.is_empty() {
                service.slug.as_str()
            } else {
                trimmed_label
            };

            // Preserve the catalog-declared provider linkage so OAuth /
            // device-code refreshes via `sync_provider_token_to_api_keys`
            // and `push_oauth_credential_to_nodes` continue to update
            // this service after the upgrade (seventh-round Codex review
            // P2). Dropping `provider_config_id` here silently turned the
            // service into an untracked manual credential.
            let catalog_provider_config_id = catalog_service
                .as_ref()
                .and_then(|ds| ds.provider_config_id.as_deref());

            // If the user already has an active provider token for this
            // provider, reuse it — same semantics as `create_key`. That
            // path attaches the existing encrypted material so the
            // upgrade is immediately active instead of forcing a fresh
            // OAuth handshake.
            //
            // Strict gating so the reuse is tied to the deferred-auth
            // pathway:
            //  - `credential_type == "oauth2"`: only the deferred-auth
            //    branch upstream selects this type (see the "Upgrade-
            //    by-rejection → deferred-auth Provision" block). A
            //    caller-requested direct type (`bearer`/`basic`/`api_key`)
            //    must NOT silently be replaced with an OAuth access token
            //    — the proxy would then inject that token using the
            //    wrong injection scheme (thirteenth-round Codex P2).
            //  - `credential.is_empty()`: a freshly supplied secret
            //    from the caller always wins over any existing provider
            //    token.
            //  - `credential_type != "node_managed"` stays implicit via
            //    the first condition — node_managed never appears as a
            //    direct type in Provision actions from this path.
            let api_key = if credential_type == "oauth2"
                && credential.is_empty()
                && let Some(ref provider_token) = existing_provider_token
                && let Some(pid) = catalog_provider_config_id
                && deferred_auth_supported
            {
                user_api_key_service::create_api_key_from_provider_token(
                    db,
                    encryption_keys,
                    user_id,
                    label,
                    pid,
                    provider_token,
                )
                .await?
            } else {
                // Pending OAuth / device-code state: store a placeholder
                // `oauth2` record with status=pending_auth so the
                // provider flow can populate it later. Matches the
                // `pending_oauth` branch inside `create_key`.
                let is_deferred_pending =
                    credential_type == "oauth2" && credential.is_empty() && deferred_auth_supported;
                let status = if is_deferred_pending {
                    "pending_auth"
                } else {
                    "active"
                };
                // Multi-connection: an upgrade-to-OAuth placeholder gets
                // its own `connection_id`, exactly like a fresh
                // `create_key` POST. The wizard's OAuth-initiate call
                // threads it into the `OAuthState`, and the callback
                // writes the token straight onto this `UserApiKey`.
                let connection_id = is_deferred_pending.then(|| uuid::Uuid::new_v4().to_string());

                // BYO requirement gate, mirroring `create_key`. A PUT
                // upgrade to OAuth on a `credential_mode: "user"`
                // provider must supply Custom App credentials.
                if is_deferred_pending && provider_requires_byo && !byo_supplied {
                    return Err(AppError::BadRequest(
                        "This provider requires user-provided OAuth client credentials (oauth_client_id + oauth_client_secret, or copy_oauth_client_from an existing connection)".to_string(),
                    ));
                }
                let (byo_id_for_key, byo_secret_for_key) = if is_deferred_pending {
                    (byo_oauth_client_id, byo_oauth_client_secret)
                } else {
                    (None, None)
                };
                user_api_key_service::create_api_key(
                    db,
                    encryption_keys,
                    user_id,
                    user_api_key_service::CreateApiKeyParams {
                        label,
                        credential_type,
                        credential,
                        access_token: None,
                        refresh_token: None,
                        token_scopes: None,
                        expires_at: None,
                        provider_config_id: catalog_provider_config_id,
                        connection_id: connection_id.as_deref(),
                        oauth_client_id: byo_id_for_key,
                        oauth_client_secret: byo_secret_for_key,
                        status,
                        source: Some("user_created"),
                        source_id: None,
                    },
                )
                .await?
            };

            // Compare-and-set link. If a concurrent upgrade PUT already
            // attached a different `UserApiKey` to this service,
            // `link_api_key` returns `Conflict` — in that case we MUST
            // reclaim the credential record we just provisioned so it
            // does not linger as an orphan under external key
            // management (twenty-ninth-round Codex P2). We delete the
            // record directly (it's the caller's just-created row, not
            // bound to any service yet, so `delete_api_key`'s
            // "no active service references" check will succeed).
            if let Err(e) =
                user_service_service::link_api_key(db, user_id, service_id, &api_key.id).await
            {
                if matches!(e, AppError::Conflict(_))
                    && let Err(cleanup_err) =
                        user_api_key_service::delete_api_key(db, user_id, &api_key.id).await
                {
                    tracing::error!(
                        user_id = %user_id,
                        api_key_id = %api_key.id,
                        error = %cleanup_err,
                        "failed to reclaim orphaned UserApiKey after concurrent upgrade race"
                    );
                }
                return Err(e);
            }
            Ok(Some(api_key.id))
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum DisconnectTarget<'a> {
    UserService(&'a str),
    UserApiKey(&'a str),
    Provider(&'a str),
    ProviderWithExpectedStateVersion(&'a str, i64),
}

#[derive(Clone, Debug, Default)]
pub struct DisconnectOptions {
    pub cascade_grant: bool,
    pub grant_scope: Option<String>,
}

impl DisconnectOptions {
    pub fn validate(&self) -> AppResult<()> {
        if self.cascade_grant && self.grant_scope.as_deref() == Some("token") {
            return Err(AppError::BadRequest(
                "cascade_grant=true conflicts with grant_scope=token".to_string(),
            ));
        }
        if let Some(scope) = self.grant_scope.as_deref()
            && scope != "token"
        {
            return Err(AppError::BadRequest(
                "grant_scope must be token when provided".to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct DeletedKeyEvent {
    pub service_id: String,
    pub source: String,
}

#[derive(Clone, Debug)]
pub struct DisconnectResult {
    pub upstream_revocation_scheduled: bool,
    pub deleted_services: Vec<DeletedKeyEvent>,
}

#[derive(Clone, PartialEq, Eq)]
enum OAuthAppLineage {
    Platform,
    Byo([u8; 32]),
    Unknown(String),
}

struct DisconnectPlan {
    provider: Option<ProviderConfig>,
    scope: oauth_revocation::RevocationScope,
    services: Vec<UserService>,
    keys: Vec<UserApiKey>,
    provider_token: Option<UserProviderToken>,
    initiating_key_id: Option<String>,
    initiating_provider_token_id: Option<String>,
    expected_provider_token_state_version: Option<i64>,
}

#[cfg(test)]
#[derive(Default)]
struct DisconnectClaimPause {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
#[cfg(test)]
tokio::task_local! {
    static DISCONNECT_CLAIM_PAUSE: std::sync::Arc<DisconnectClaimPause>;
}
#[cfg(test)]
async fn disconnect_claim_checkpoint() {
    if let Ok(pause) = DISCONNECT_CLAIM_PAUSE.try_with(Clone::clone) {
        pause.entered.notify_one();
        pause.release.notified().await;
    }
}

/// Shared local-teardown and remote-revocation orchestration for every OAuth
/// deletion surface. No upstream work is handed off until all local writes
/// represented by the plan have completed successfully.
pub async fn disconnect_credentials(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    owner_id: &str,
    actor: &AuditActor,
    target: DisconnectTarget<'_>,
    options: DisconnectOptions,
) -> AppResult<DisconnectResult> {
    disconnect_credentials_with_expected_siblings(
        db,
        encryption_keys,
        owner_id,
        actor,
        target,
        options,
        None,
    )
    .await
}

/// Variant used by assistant destructive actions. When a grant-cascade
/// confirmation was shown to a human, the exact sibling rows shown in that
/// response are supplied here and compared inside the same plan build that
/// drives deletion.
pub async fn disconnect_credentials_with_expected_siblings(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    owner_id: &str,
    actor: &AuditActor,
    target: DisconnectTarget<'_>,
    options: DisconnectOptions,
    expected_siblings: Option<&[(String, String, String)]>,
) -> AppResult<DisconnectResult> {
    disconnect_credentials_with_audit(
        db,
        encryption_keys,
        owner_id,
        actor,
        target,
        options,
        expected_siblings,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn disconnect_credentials_with_audit(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    owner_id: &str,
    actor: &AuditActor,
    target: DisconnectTarget<'_>,
    options: DisconnectOptions,
    expected_siblings: Option<&[(String, String, String)]>,
    audit: Option<&crate::models::security_effect_intent::SecurityEffectIntent>,
) -> AppResult<DisconnectResult> {
    options.validate()?;
    let plan = build_disconnect_plan(
        db,
        encryption_keys,
        owner_id,
        target,
        &options,
        expected_siblings,
    )
    .await?;
    let excluded_service_ids: Vec<String> = plan
        .services
        .iter()
        .map(|service| service.id.clone())
        .collect();

    for key in &plan.keys {
        user_api_key_service::ensure_api_key_not_in_use(
            db,
            owner_id,
            &key.id,
            &excluded_service_ids,
        )
        .await?;
    }

    user_service_service::deactivate_user_services(
        db,
        owner_id,
        &actor.user_id,
        &excluded_service_ids,
    )
    .await?;

    let grant_effect_id = (plan.scope == oauth_revocation::RevocationScope::Grant)
        .then(|| uuid::Uuid::new_v4().to_string());
    let claim_context = DisconnectClaim {
        db,
        keys: encryption_keys,
        owner: owner_id,
        audit: plan.initiating_provider_token_id.as_deref().zip(audit),
        provider: plan.provider.as_ref(),
        scope: plan.scope,
        actor,
        cascade_record_count: plan.keys.len() + usize::from(plan.provider_token.is_some()),
        grant_effect_id: grant_effect_id.as_deref(),
        remote_key_id: plan.initiating_key_id.as_deref().filter(|id| {
            plan.keys
                .iter()
                .any(|key| key.id == *id && key.connection_id.is_some())
        }),
    };
    let mut sources: Vec<_> = plan
        .keys
        .iter()
        .map(|key| (USER_API_KEYS, key.id.as_str(), None))
        .collect();
    if let Some(token) = plan.provider_token.as_ref() {
        sources.push((
            USER_PROVIDER_TOKENS,
            token.id.as_str(),
            plan.expected_provider_token_state_version,
        ));
    }
    // The first source supplies the one grant capability. Claim the planner's
    // selected source first; every subsequent local removal atomically refers
    // to that same durable intent, including recovery from a partial cascade.
    if plan.scope == oauth_revocation::RevocationScope::Grant {
        sources.sort_by_key(|(collection, id, _)| {
            !if *collection == USER_API_KEYS {
                claim_context.remote_key_id == Some(*id)
            } else {
                claim_context.remote_key_id.is_none()
            }
        });
    }
    let mut effect_ids = std::collections::BTreeSet::new();
    let mut claimed_keys = Vec::new();
    let mut claimed_provider_token = None;
    for (collection, id, expected) in sources {
        match claim_disconnect_source(&claim_context, collection, id, expected).await? {
            Some((claimed, effect)) => {
                effect_ids.extend(effect);
                if collection == USER_API_KEYS {
                    claimed_keys
                        .push(bson::from_document::<UserApiKey>(claimed).map_err(|_| {
                            AppError::Internal("Invalid claimed credential".into())
                        })?);
                } else {
                    claimed_provider_token = Some(
                        bson::from_document::<UserProviderToken>(claimed)
                            .map_err(|_| AppError::Internal("Invalid claimed token".into()))?,
                    );
                }
                #[cfg(test)]
                disconnect_claim_checkpoint().await;
            }
            None if plan.initiating_key_id.as_deref() == Some(id)
                || plan.initiating_provider_token_id.as_deref() == Some(id) =>
            {
                return Err(AppError::NotFound("Disconnect credential not found".into()));
            }
            None => {}
        }
    }
    for key in &claimed_keys {
        if let Some(encrypted) = key.credential_encrypted.as_deref()
            && let Ok(plaintext) = super::credential_record_service::CredentialRecord::key(key)
                .decrypt(encryption_keys, "credential_encrypted", encrypted)
                .await
        {
            super::provider_token_exchange_service::retire_credential(&plaintext).await;
        }
        user_api_key_service::cleanup_claimed_api_key(db, owner_id, &key.id).await?;
    }

    if claimed_provider_token.is_none()
        && plan.scope == oauth_revocation::RevocationScope::Token
        && let Some(initiating_key) = claimed_keys.iter().find(|key| {
            plan.initiating_key_id.as_deref() == Some(key.id.as_str())
                && key.connection_id.is_none()
        })
        && let Some(provider_id) = initiating_key.provider_config_id.as_deref()
        && let Some(token) =
            find_legacy_provider_token_if_last_key(db, owner_id, provider_id, None).await?
        && let Some((claimed, effect)) =
            claim_disconnect_source(&claim_context, USER_PROVIDER_TOKENS, &token.id, None).await?
    {
        effect_ids.extend(effect);
        claimed_provider_token = Some(
            bson::from_document(claimed)
                .map_err(|_| AppError::Internal("Invalid claimed token".into()))?,
        );
    }

    if let Some(token) = claimed_provider_token.as_ref() {
        user_api_key_service::sync_provider_token_to_api_keys(
            db,
            encryption_keys,
            owner_id,
            &token.provider_config_id,
        )
        .await?;
    }

    let mut deleted_endpoints = HashSet::new();
    for service in &plan.services {
        if deleted_endpoints.insert(service.endpoint_id.clone()) {
            let service_ids: Vec<_> = plan
                .services
                .iter()
                .filter(|s| s.endpoint_id == service.endpoint_id)
                .map(|s| s.id.clone())
                .collect();
            user_endpoint_service::delete_service_endpoint(
                db,
                owner_id,
                &service.endpoint_id,
                &service_ids,
            )
            .await?;
        }
    }
    let deleted_services: Vec<DeletedKeyEvent> = plan
        .services
        .iter()
        .map(|service| DeletedKeyEvent {
            service_id: service.id.clone(),
            source: if service.catalog_service_id.is_some() {
                "catalog".to_string()
            } else {
                "custom".to_string()
            },
        })
        .collect();
    for event in &deleted_services {
        audit_service::log_async(
            db.clone(),
            Some(actor.user_id.clone()),
            "key_deleted".to_string(),
            Some(serde_json::json!({
                "owner_id": owner_id,
                "user_service_id": event.service_id,
                "source": event.source,
                "cascade_grant": options.cascade_grant,
            })),
            actor.ip_address.clone(),
            actor.user_agent.clone(),
            actor.api_key_id.clone(),
            actor.api_key_name.clone(),
        );
    }

    let mut upstream_revocation_scheduled = false;
    for effect_id in effect_ids {
        // No fire-and-forget capability: each ID already committed with its
        // exact source claim. Saturation/crash leaves it for the shared worker.
        upstream_revocation_scheduled |=
            hand_off_remote_revocation(db, encryption_keys, &effect_id).await?;
    }

    Ok(DisconnectResult {
        upstream_revocation_scheduled,
        deleted_services,
    })
}

/// Build the destructive plan without applying it. This is intentionally
/// called before an assistant receipt is reserved so a deliberate confirmation
/// response does not leave a pending receipt behind.
pub async fn ensure_disconnect_confirmation(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    owner_id: &str,
    target: DisconnectTarget<'_>,
    options: DisconnectOptions,
) -> AppResult<()> {
    options.validate()?;
    build_disconnect_plan(db, encryption_keys, owner_id, target, &options, None)
        .await
        .map(|_| ())
}

async fn build_disconnect_plan(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    owner_id: &str,
    target: DisconnectTarget<'_>,
    options: &DisconnectOptions,
    expected_siblings: Option<&[(String, String, String)]>,
) -> AppResult<DisconnectPlan> {
    let (
        primary_service,
        initiating_key,
        initiating_token,
        provider_id,
        expected_provider_token_state_version,
    ) = match target {
        DisconnectTarget::UserService(service_id) => {
            let service = user_service_service::get_user_service(db, owner_id, service_id).await?;
            let key = match service.api_key_id.as_deref() {
                Some(key_id) => user_api_key_service::find_api_key(db, owner_id, key_id).await?,
                None => None,
            };
            let provider_id = key.as_ref().and_then(|key| key.provider_config_id.clone());
            (Some(service), key, None, provider_id, None)
        }
        DisconnectTarget::UserApiKey(key_id) => {
            let key = user_api_key_service::get_api_key(db, owner_id, key_id).await?;
            let provider_id = key.provider_config_id.clone();
            (None, Some(key), None, provider_id, None)
        }
        DisconnectTarget::Provider(provider_id) => {
            let token = db
                .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
                .find_one(doc! {
                    "user_id": owner_id,
                    "provider_config_id": provider_id,
                    "status": { "$ne": "revoked" },
                })
                .await?
                .ok_or_else(|| {
                    AppError::NotFound("No active token found for this provider".to_string())
                })?;
            (None, None, Some(token), Some(provider_id.to_string()), None)
        }
        DisconnectTarget::ProviderWithExpectedStateVersion(provider_id, expected) => {
            let token = db
                .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
                .find_one(doc! {
                    "user_id": owner_id,
                    "provider_config_id": provider_id,
                    "status": { "$ne": "revoked" },
                })
                .await?
                .ok_or_else(|| {
                    AppError::NotFound("No active token found for this provider".to_string())
                })?;
            if token.state_version != expected {
                return Err(AppError::Conflict(
                    "the provider token changed since this action was prepared".to_string(),
                ));
            }
            (
                None,
                None,
                Some(token),
                Some(provider_id.to_string()),
                Some(expected),
            )
        }
    };
    let provider = match provider_id.as_deref() {
        Some(provider_id) => {
            db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
                .find_one(doc! { "_id": provider_id })
                .await?
        }
        None => None,
    };
    let token_scope_requested = options.grant_scope.as_deref() == Some("token");
    let grant_capable = provider
        .as_ref()
        .and_then(oauth_revocation::effective_revocation)
        .is_some_and(|config| oauth_revocation::grant_capable(&config));
    let initiating_is_legacy_copy = initiating_key
        .as_ref()
        .is_some_and(|key| key.connection_id.is_none());
    let use_grant_flow = grant_capable && !token_scope_requested && !initiating_is_legacy_copy;

    if !use_grant_flow {
        // A credential that another active service still uses outlives this one.
        let shared = match (primary_service.as_ref(), initiating_key.as_ref()) {
            (Some(service), Some(key)) => {
                let deleted = std::slice::from_ref(&service.id);
                user_api_key_service::api_key_in_use(db, owner_id, &key.id, deleted).await?
            }
            _ => false,
        };
        let keys = initiating_key.iter().filter(|_| !shared).cloned();
        return Ok(DisconnectPlan {
            provider,
            scope: oauth_revocation::RevocationScope::Token,
            services: primary_service.into_iter().collect(),
            keys: keys.collect(),
            provider_token: initiating_token.clone(),
            initiating_key_id: initiating_key.map(|key| key.id),
            initiating_provider_token_id: initiating_token.map(|token| token.id),
            expected_provider_token_state_version,
        });
    }

    let provider = provider.ok_or_else(|| AppError::NotFound("Provider not found".to_string()))?;
    let provider_id = provider.id.clone();
    let active_provider_token = match initiating_token.as_ref() {
        Some(token) => Some(token.clone()),
        None => {
            db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
                .find_one(doc! {
                    "user_id": owner_id,
                    "provider_config_id": &provider_id,
                    "status": { "$ne": "revoked" },
                })
                .await?
        }
    };
    let initiating_lineage = if let Some(key) = initiating_key.as_ref() {
        key_oauth_app_lineage(
            encryption_keys,
            key,
            active_provider_token.as_ref(),
            db,
            &provider,
        )
        .await
    } else if let Some(token) = initiating_token.as_ref() {
        provider_token_oauth_app_lineage(db, encryption_keys, &provider, token).await
    } else {
        OAuthAppLineage::Unknown("missing-initiator".to_string())
    };

    let all_keys: Vec<UserApiKey> =
        crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
            .find(doc! {
                "user_id": owner_id,
                "provider_config_id": &provider_id,
                "status": { "$nin": ["revoked", "failed"] },
                "credential_type": { "$ne": "node_managed" },
            })
            .await?
            .try_collect()
            .await?;
    let mut affected_keys = Vec::new();
    let mut unaffected_keys = Vec::new();
    for key in all_keys {
        let lineage = key_oauth_app_lineage(
            encryption_keys,
            &key,
            active_provider_token.as_ref(),
            db,
            &provider,
        )
        .await;
        if lineage == initiating_lineage {
            affected_keys.push(key);
        } else {
            unaffected_keys.push(key);
        }
    }
    // The initiating credential may already be failed or revoked. It still
    // belongs to the service being deleted and must be reclaimed locally.
    if let Some(key) = initiating_key.as_ref()
        && !affected_keys.iter().any(|candidate| candidate.id == key.id)
    {
        unaffected_keys.retain(|candidate| candidate.id != key.id);
        affected_keys.push(key.clone());
    }
    let affected_key_ids: Vec<String> = affected_keys.iter().map(|key| key.id.clone()).collect();
    let unaffected_key_ids: Vec<String> =
        unaffected_keys.iter().map(|key| key.id.clone()).collect();
    let mut affected_services = retained_services_for_keys(db, owner_id, &affected_key_ids).await?;
    let unaffected_services = retained_services_for_keys(db, owner_id, &unaffected_key_ids).await?;
    if let Some(service) = primary_service.as_ref()
        && !affected_services
            .iter()
            .any(|candidate| candidate.id == service.id)
    {
        affected_services.push(service.clone());
    }
    let primary_service_id = primary_service.as_ref().map(|service| service.id.as_str());
    let mut siblings: Vec<GrantCascadeSibling> = affected_services
        .iter()
        .filter(|service| Some(service.id.as_str()) != primary_service_id)
        .map(grant_sibling_from_service)
        .collect();
    let initiating_key_id = initiating_key.as_ref().map(|key| key.id.as_str());
    for key in &affected_keys {
        if Some(key.id.as_str()) == initiating_key_id
            || affected_services
                .iter()
                .any(|service| service.api_key_id.as_deref() == Some(key.id.as_str()))
        {
            continue;
        }
        siblings.push(GrantCascadeSibling {
            user_service_id: String::new(),
            name: key.label.clone(),
            slug: String::new(),
        });
    }
    let provider_token_lineage = match active_provider_token.as_ref() {
        Some(token) => {
            Some(provider_token_oauth_app_lineage(db, encryption_keys, &provider, token).await)
        }
        None => None,
    };
    let provider_token_affected = provider_token_lineage.as_ref() == Some(&initiating_lineage);
    let provider_token_is_sibling = provider_token_affected && initiating_token.is_none();
    if provider_token_is_sibling {
        siblings.push(GrantCascadeSibling {
            user_service_id: String::new(),
            name: format!("{} provider connection", provider.name),
            slug: String::new(),
        });
    }
    let mut unaffected_other_app: Vec<GrantCascadeSibling> = unaffected_services
        .iter()
        .map(grant_sibling_from_service)
        .collect();
    for key in &unaffected_keys {
        if unaffected_services
            .iter()
            .any(|service| service.api_key_id.as_deref() == Some(key.id.as_str()))
        {
            continue;
        }
        unaffected_other_app.push(GrantCascadeSibling {
            user_service_id: String::new(),
            name: key.label.clone(),
            slug: String::new(),
        });
    }

    if options.cascade_grant {
        if let Some(expected) = expected_siblings {
            let mut actual_signatures: Vec<(String, String, String)> = siblings
                .iter()
                .map(|sibling| {
                    (
                        sibling.user_service_id.clone(),
                        sibling.name.clone(),
                        sibling.slug.clone(),
                    )
                })
                .collect();
            let mut expected_signatures = expected.to_vec();
            actual_signatures.sort();
            expected_signatures.sort();
            if actual_signatures != expected_signatures {
                return Err(AppError::Conflict(
                    "the grant-cascade sibling set changed; review the confirmation again"
                        .to_string(),
                ));
            }
        }
    } else if !siblings.is_empty() {
        return Err(AppError::GrantCascadeConfirmationRequired(Box::new(
            GrantCascadePayload {
                provider_slug: provider.slug.clone(),
                provider_name: provider.name.clone(),
                revokes_grant: true,
                siblings,
                unaffected_other_app,
                token_scope_available: oauth_revocation::effective_revocation(&provider)
                    .is_some_and(|config| config.style != "facebook_deauth"),
            },
        )));
    }

    let services = if matches!(target, DisconnectTarget::UserApiKey(_)) && !options.cascade_grant {
        Vec::new()
    } else {
        affected_services
    };
    Ok(DisconnectPlan {
        provider: Some(provider),
        scope: oauth_revocation::RevocationScope::Grant,
        services,
        keys: affected_keys,
        provider_token: provider_token_affected
            .then_some(active_provider_token)
            .flatten(),
        initiating_key_id: initiating_key.map(|key| key.id),
        initiating_provider_token_id: initiating_token.map(|token| token.id),
        expected_provider_token_state_version,
    })
}

async fn retained_services_for_keys(
    db: &mongodb::Database,
    owner_id: &str,
    key_ids: &[String],
) -> AppResult<Vec<UserService>> {
    if key_ids.is_empty() {
        return Ok(Vec::new());
    }
    let services: Vec<UserService> = crate::services::service_history::collection::<UserService>(
        db,
        crate::models::user_service::COLLECTION_NAME,
    )
    .find(doc! {
        "user_id": owner_id,
        "api_key_id": { "$in": key_ids },
        "deleted_at": null,
    })
    .await?
    .try_collect()
    .await?;
    // Older deleted rows have no deleted_at marker. An extant endpoint
    // distinguishes a disabled connection from one of those tombstones.
    let disabled_endpoint_ids: Vec<&str> = services
        .iter()
        .filter(|service| !service.is_active)
        .map(|service| service.endpoint_id.as_str())
        .collect();
    if disabled_endpoint_ids.is_empty() {
        return Ok(services);
    }
    let retained_endpoint_ids: HashSet<String> = db
        .collection::<UserEndpoint>(crate::models::user_endpoint::COLLECTION_NAME)
        .distinct(
            "_id",
            doc! { "_id": { "$in": disabled_endpoint_ids }, "user_id": owner_id },
        )
        .await?
        .into_iter()
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect();
    Ok(services
        .into_iter()
        .filter(|service| service.is_active || retained_endpoint_ids.contains(&service.endpoint_id))
        .collect())
}

fn grant_sibling_from_service(service: &UserService) -> GrantCascadeSibling {
    GrantCascadeSibling {
        user_service_id: service.id.clone(),
        name: service.slug.clone(),
        slug: service.slug.clone(),
    }
}

async fn key_oauth_app_lineage(
    encryption_keys: &EncryptionKeys,
    key: &UserApiKey,
    legacy_token: Option<&UserProviderToken>,
    db: &mongodb::Database,
    provider: &ProviderConfig,
) -> OAuthAppLineage {
    if key.connection_id.is_none()
        && let Some(token) = legacy_token
    {
        return provider_token_oauth_app_lineage(db, encryption_keys, provider, token).await;
    }
    match key.credential_source.as_deref() {
        Some("platform") => OAuthAppLineage::Platform,
        Some("byo") => hash_encrypted_client_id(encryption_keys, key).await,
        _ if key.user_oauth_client_id_encrypted.is_some() => {
            hash_encrypted_client_id(encryption_keys, key).await
        }
        _ => OAuthAppLineage::Platform,
    }
}

async fn hash_encrypted_client_id(
    encryption_keys: &EncryptionKeys,
    key: &UserApiKey,
) -> OAuthAppLineage {
    let Some(encrypted) = key.user_oauth_client_id_encrypted.as_deref() else {
        return OAuthAppLineage::Unknown(key.id.clone());
    };
    match super::credential_record_service::CredentialRecord::key(key)
        .decrypt(encryption_keys, "user_oauth_client_id_encrypted", encrypted)
        .await
    {
        Ok(plaintext) => OAuthAppLineage::Byo(Sha256::digest(plaintext.as_slice()).into()),
        Err(_) => OAuthAppLineage::Unknown(key.id.clone()),
    }
}

async fn provider_token_oauth_app_lineage(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    provider: &ProviderConfig,
    token: &UserProviderToken,
) -> OAuthAppLineage {
    if token.credential_user_id.is_none() {
        return OAuthAppLineage::Platform;
    }
    match user_credentials_service::resolve_token_oauth_credentials(
        db,
        encryption_keys,
        provider,
        token.credential_user_id.as_deref(),
    )
    .await
    {
        Ok(credentials) => {
            OAuthAppLineage::Byo(Sha256::digest(credentials.client_id.as_bytes()).into())
        }
        Err(_) => OAuthAppLineage::Unknown(token.id.clone()),
    }
}

async fn find_legacy_provider_token_if_last_key(
    db: &mongodb::Database,
    owner_id: &str,
    provider_id: &str,
    mut session: Option<&mut mongodb::ClientSession>,
) -> AppResult<Option<UserProviderToken>> {
    let keys = crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS);
    let count = keys.count_documents(doc! {
        "user_id": owner_id,
        "provider_config_id": provider_id,
        "connection_id": null,
        "status": { "$nin": ["revoked", "failed"] },
        "credential_type": { "$ne": "node_managed" },
    });
    let remaining = match session.as_deref_mut() {
        Some(tx) => count.session(tx).await?,
        None => count.await?,
    };
    if remaining > 0 {
        return Ok(None);
    }
    let tokens = db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS);
    let find = tokens.find_one(doc! {
        "user_id": owner_id,
        "provider_config_id": provider_id,
        "status": { "$ne": "revoked" },
    });
    Ok(match session {
        Some(tx) => find.session(tx).await?,
        None => find.await?,
    })
}

/// Authenticate outside the retry transaction; exact BSON CAS makes the
/// retained capability and local removal one indivisible majority commit.
struct DisconnectClaim<'a> {
    db: &'a mongodb::Database,
    keys: &'a EncryptionKeys,
    owner: &'a str,
    provider: Option<&'a ProviderConfig>,
    scope: oauth_revocation::RevocationScope,
    actor: &'a AuditActor,
    cascade_record_count: usize,
    grant_effect_id: Option<&'a str>,
    remote_key_id: Option<&'a str>,
    audit: Option<(
        &'a str,
        &'a crate::models::security_effect_intent::SecurityEffectIntent,
    )>,
}
async fn claim_disconnect_source(
    context: &DisconnectClaim<'_>,
    collection: &str,
    id: &str,
    expected_state_version: Option<i64>,
) -> AppResult<Option<(bson::Document, Option<String>)>> {
    let DisconnectClaim {
        db,
        keys,
        owner,
        provider,
        scope,
        actor,
        cascade_record_count,
        grant_effect_id,
        remote_key_id,
        audit,
    } = *context;
    let collection = match collection {
        USER_API_KEYS => USER_API_KEYS,
        USER_PROVIDER_TOKENS => USER_PROVIDER_TOKENS,
        _ => return Err(AppError::Internal("Invalid disconnect collection".into())),
    };
    let Some(raw) = db
        .collection::<bson::Document>(collection)
        .find_one(doc! {"_id":id,"user_id":owner})
        .await?
    else {
        return Ok(None);
    };
    if collection == USER_PROVIDER_TOKENS && raw.get_str("status").ok() == Some("revoked") {
        return Ok(None);
    }
    if collection == USER_PROVIDER_TOKENS {
        let token: UserProviderToken = bson::from_document(raw.clone())
            .map_err(|_| AppError::Internal("Invalid disconnect token".into()))?;
        if expected_state_version.is_some_and(|expected| expected != token.state_version) {
            return Err(AppError::Conflict(
                "The provider token changed since this action was prepared".into(),
            ));
        }
    }
    let (credentials, access, refresh, failed) = if let Some(provider) = provider {
        if collection == USER_API_KEYS {
            let key: UserApiKey = bson::from_document(raw.clone())
                .map_err(|_| AppError::Internal("Invalid disconnect credential".into()))?;
            resolve_revocation_material(db, keys, provider, RemoteCredentialSource::Key(&key)).await
        } else {
            let token: UserProviderToken = bson::from_document(raw.clone())
                .map_err(|_| AppError::Internal("Invalid disconnect token".into()))?;
            resolve_revocation_material(
                db,
                keys,
                provider,
                RemoteCredentialSource::ProviderToken(&token),
            )
            .await
        }
    } else {
        let mut values = Vec::new();
        for field in ["access_token_encrypted", "refresh_token_encrypted"] {
            let value = match raw.get(field).filter(|v| **v != bson::Bson::Null) {
                Some(value) => {
                    let bytes = super::record_field_service::stored_bytes(value)?;
                    let plaintext = super::credential_record_service::decrypt_stored_field(
                        keys, collection, &raw, field, &bytes,
                    )
                    .await?;
                    Some(Zeroizing::new(
                        std::str::from_utf8(&plaintext)
                            .map_err(|_| {
                                AppError::Internal("Invalid disconnect credential encoding".into())
                            })?
                            .to_owned(),
                    ))
                }
                None => None,
            };
            values.push(value);
        }
        (None, values.remove(0), values.remove(0), false)
    };
    if failed {
        return Err(AppError::Internal(
            "Disconnect credential authentication failed".into(),
        ));
    }
    let selected = scope == oauth_revocation::RevocationScope::Grant
        || if collection == USER_API_KEYS {
            remote_key_id == Some(id)
        } else {
            remote_key_id.is_none()
        };
    let effect = if selected && (access.is_some() || refresh.is_some()) {
        let material = match provider {
            Some(provider) => super::personal_erasure_service::provider::RevocationMaterial::new(
                provider.clone(),
                credentials,
                access,
                refresh,
            ),
            None => {
                super::personal_erasure_service::provider::RevocationMaterial::unattributed_oauth(
                    access, refresh,
                )
            }
        };
        let mut effect = super::personal_erasure_service::provider::prepare_disconnect_effect(
            keys,
            owner,
            material,
            scope,
            collection,
            id,
            grant_effect_id,
        )
        .await?;
        effect.insert("audit_actor",doc! {"user_id":&actor.user_id,"ip_address":&actor.ip_address,
            "user_agent":&actor.user_agent,"api_key_id":&actor.api_key_id,"api_key_name":&actor.api_key_name});
        effect.insert(
            "cascade_record_count",
            i64::try_from(cascade_record_count).unwrap_or(i64::MAX),
        );
        Some(effect)
    } else {
        None
    };
    let audit = audit
        .filter(|(target, _)| collection == USER_PROVIDER_TOKENS && *target == id)
        .map(|(_, audit)| audit);
    let context = (db, collection, &raw, &effect, audit);
    let result = super::service_history::transaction::run_send(db, &context, |tx, context| {
        Box::pin(claim_disconnect_in_session(tx, context))
    })
    .await
    .map_err(super::api_key_mutation_service::map_transaction_error)?;
    Ok(result.map(|row| {
        (
            row,
            effect
                .as_ref()
                .and_then(|e| e.get_str("_id").ok())
                .map(str::to_owned),
        )
    }))
}

type DisconnectSource<'a> = (
    &'a mongodb::Database,
    &'a str,
    &'a bson::Document,
    &'a Option<bson::Document>,
    Option<&'a crate::models::security_effect_intent::SecurityEffectIntent>,
);
async fn claim_disconnect_in_session(
    tx: &mut super::service_history::transaction::Transaction,
    context: &DisconnectSource<'_>,
) -> mongodb::error::Result<Option<bson::Document>> {
    let &(db, collection, raw, effect, audit) = context;
    let filter = doc! {"_id":raw.get("_id").cloned().unwrap_or(bson::Bson::Null),
    "$expr":{"$eq":["$$ROOT",{"$literal":raw}]}};
    let claimed = if collection == USER_API_KEYS {
        super::service_history::collection::<bson::Document>(db, collection)
            .find_one_and_delete(filter)
            .session(tx)
            .await?
    } else {
        db.collection::<bson::Document>(collection).find_one_and_update(filter, vec![doc! {"$set":{
                    "status":"revoked","api_key_encrypted":bson::Bson::Null,
                    "access_token_encrypted":bson::Bson::Null,"refresh_token_encrypted":bson::Bson::Null,
                    "secret_context_versions":{"$literal":{}},"updated_at":"$$NOW",
                    "state_version":{"$add":[{"$ifNull":["$state_version",0_i64]},1_i64]},
                }}]).return_document(mongodb::options::ReturnDocument::Before).session(&mut **tx).await?
    };
    if claimed.is_none() {
        return Err(super::api_key_mutation_service::abort_transaction(
            AppError::Conflict("Disconnect credential changed before removal".into()),
        ));
    }
    if let Some(effect) = effect {
        db.collection::<bson::Document>(super::personal_erasure_service::provider::EFFECTS)
            .update_one(
                doc! {"_id":effect.get("_id").cloned()},
                doc! {"$setOnInsert":effect},
            )
            .upsert(true)
            .session(&mut **tx)
            .await?;
    }
    if let Some(audit) = audit {
        super::api_key_mutation_service::transaction_result(
            super::security_effect_service::enqueue_in_session(db, tx, std::slice::from_ref(audit))
                .await,
        )?;
    }
    Ok(claimed)
}

enum RemoteCredentialSource<'a> {
    Key(&'a UserApiKey),
    ProviderToken(&'a UserProviderToken),
}

async fn resolve_revocation_material(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    provider: &ProviderConfig,
    source: RemoteCredentialSource<'_>,
) -> (
    Option<user_credentials_service::ResolvedOAuthCredentials>,
    Option<Zeroizing<String>>,
    Option<Zeroizing<String>>,
    bool,
) {
    if provider.apex_profile.is_some() {
        return (None, None, None, false);
    }
    match source {
        RemoteCredentialSource::Key(key) => {
            let credentials = user_credentials_service::decrypt_claimed_key_oauth_credentials(
                encryption_keys,
                provider,
                key,
            )
            .await
            .ok();
            let access = match key.access_token_encrypted.as_deref() {
                Some(ciphertext) => super::credential_record_service::CredentialRecord::key(key)
                    .text(encryption_keys, "access_token_encrypted", ciphertext)
                    .await
                    .ok(),
                None => None,
            };
            let refresh = match key.refresh_token_encrypted.as_deref() {
                Some(ciphertext) => super::credential_record_service::CredentialRecord::key(key)
                    .text(encryption_keys, "refresh_token_encrypted", ciphertext)
                    .await
                    .ok(),
                None => None,
            };
            let failed = (key.access_token_encrypted.is_some() && access.is_none())
                || (key.refresh_token_encrypted.is_some() && refresh.is_none());
            (credentials, access, refresh, failed)
        }
        RemoteCredentialSource::ProviderToken(token) => {
            let credentials = user_credentials_service::resolve_token_oauth_credentials(
                db,
                encryption_keys,
                provider,
                token.credential_user_id.as_deref(),
            )
            .await
            .ok();
            let access = match token.access_token_encrypted.as_deref() {
                Some(ciphertext) => {
                    super::credential_record_service::CredentialRecord::token(token)
                        .text(encryption_keys, "access_token_encrypted", ciphertext)
                        .await
                        .ok()
                }
                None => None,
            };
            let refresh = match token.refresh_token_encrypted.as_deref() {
                Some(ciphertext) => {
                    super::credential_record_service::CredentialRecord::token(token)
                        .text(encryption_keys, "refresh_token_encrypted", ciphertext)
                        .await
                        .ok()
                }
                None => None,
            };
            let failed = (token.access_token_encrypted.is_some() && access.is_none())
                || (token.refresh_token_encrypted.is_some() && refresh.is_none());
            (credentials, access, refresh, failed)
        }
    }
}

/// Use the same OAuth app lineage as ordinary disconnect. The preparation
/// marker contains no token fingerprint and is never compared across owners.
pub(crate) async fn erasure_credential_group(
    db: &mongodb::Database,
    keys: &EncryptionKeys,
    collection: &str,
    raw: &bson::Document,
) -> AppResult<bson::Document> {
    let owner = raw
        .get_str("user_id")
        .map_err(|_| AppError::Internal("Invalid credential owner".into()))?;
    let id = raw
        .get_str("_id")
        .map_err(|_| AppError::Internal("Invalid credential identity".into()))?;
    let provider_id = raw.get_str("provider_config_id").ok();
    let provider = match provider_id {
        Some(id) => {
            db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
                .find_one(doc! {"_id":id})
                .await?
        }
        None => None,
    };
    let lineage = if let Some(provider) = provider.as_ref() {
        if collection == USER_API_KEYS {
            let key: UserApiKey = bson::from_document(raw.clone())
                .map_err(|_| AppError::Internal("Invalid credential source".into()))?;
            let legacy = if key.connection_id.is_none() {
                db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS).find_one(doc! {"user_id":owner,"provider_config_id":&provider.id,"status":{"$ne":"revoked"}}).await?
            } else {
                None
            };
            key_oauth_app_lineage(keys, &key, legacy.as_ref(), db, provider).await
        } else {
            let token: UserProviderToken = bson::from_document(raw.clone())
                .map_err(|_| AppError::Internal("Invalid credential source".into()))?;
            provider_token_oauth_app_lineage(db, keys, provider, &token).await
        }
    } else {
        OAuthAppLineage::Unknown(id.to_owned())
    };
    let lineage = match lineage {
        OAuthAppLineage::Platform => "platform".to_owned(),
        OAuthAppLineage::Byo(hash) => format!("byo:{}", hex::encode(hash)),
        OAuthAppLineage::Unknown(id) => format!("unknown:{id}"),
    };
    let group = hex::encode(Sha256::digest(
        serde_json::to_vec(&(owner, provider_id, &lineage))
            .map_err(|_| AppError::Internal("Credential group encoding failed".into()))?,
    ));
    let config = provider
        .as_ref()
        .and_then(oauth_revocation::effective_revocation);
    Ok(doc! {"group":group,"app_lineage":lineage,
    "non_legacy":collection==USER_PROVIDER_TOKENS || raw.get_str("connection_id").is_ok(),
    "revokes_grant":config.as_ref().is_some_and(|config|config.revokes_grant),
    "grant_wide_only":config.as_ref().is_some_and(|config|config.effect_scope==Some(crate::models::provider_config::RevocationEffectScope::GrantWide) || config.style=="facebook_deauth")})
}

/// Capture a personally owned credential; preparation supplies its group scope.
pub(crate) async fn prepare_erasure_revocation(
    db: &mongodb::Database,
    keys: &EncryptionKeys,
    owner: &str,
    collection: &str,
    raw: &bson::Document,
) -> AppResult<Option<super::personal_erasure_service::provider::RevocationMaterial>> {
    let (provider, source_key, source_token) = if collection == USER_API_KEYS {
        let key: UserApiKey = bson::from_document(raw.clone())
            .map_err(|_| AppError::Internal("Invalid erasure credential".into()))?;
        if key.access_token_encrypted.is_none() && key.refresh_token_encrypted.is_none() {
            return Ok(None);
        }
        if key.credential_type == "gcp_service_account" {
            if key.refresh_token_encrypted.is_some() {
                return Err(AppError::Conflict(
                    "Unexpected GCP service-account refresh material requires repair".into(),
                ));
            }
            let access = super::credential_record_service::CredentialRecord::key(&key)
                .text(
                    keys,
                    "access_token_encrypted",
                    key.access_token_encrypted.as_deref().ok_or_else(|| {
                        AppError::Conflict(
                            "GCP service-account token attribution requires repair".into(),
                        )
                    })?,
                )
                .await?;
            return Ok(Some(
                super::personal_erasure_service::provider::RevocationMaterial::gcp_service_account(
                    access,
                    key.expires_at,
                ),
            ));
        }
        if key.provider_config_id.is_none() {
            let record = super::credential_record_service::CredentialRecord::key(&key);
            let access = match key.access_token_encrypted.as_deref() {
                Some(bytes) => Some(record.text(keys, "access_token_encrypted", bytes).await?),
                None => None,
            };
            let refresh = match key.refresh_token_encrypted.as_deref() {
                Some(bytes) => Some(record.text(keys, "refresh_token_encrypted", bytes).await?),
                None => None,
            };
            return Ok(Some(
                super::personal_erasure_service::provider::RevocationMaterial::unattributed_oauth(
                    access, refresh,
                ),
            ));
        }
        let plan = build_disconnect_plan(
            db,
            keys,
            owner,
            DisconnectTarget::UserApiKey(&key.id),
            &DisconnectOptions {
                cascade_grant: false,
                grant_scope: Some("token".into()),
            },
            None,
        )
        .await?;
        (plan.provider, Some(key), None)
    } else {
        let token: UserProviderToken = bson::from_document(raw.clone())
            .map_err(|_| AppError::Internal("Invalid erasure provider token".into()))?;
        if token.access_token_encrypted.is_none() && token.refresh_token_encrypted.is_none() {
            return Ok(None);
        }
        let provider = db
            .collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .find_one(doc! {"_id":&token.provider_config_id})
            .await?;
        (provider, None, Some(token))
    };
    let provider = provider.ok_or_else(|| {
        AppError::Conflict("Provider configuration is required for credential revocation".into())
    })?;
    if provider.apex_profile.is_some() {
        return Ok(None);
    }
    let source = if let Some(key) = source_key.as_ref() {
        RemoteCredentialSource::Key(key)
    } else {
        RemoteCredentialSource::ProviderToken(source_token.as_ref().unwrap())
    };
    let (credentials, access_token, refresh_token, failed) =
        resolve_revocation_material(db, keys, &provider, source).await;
    if failed {
        return Err(AppError::Internal(
            "Credential revocation material could not be authenticated".into(),
        ));
    }
    Ok(Some(
        super::personal_erasure_service::provider::RevocationMaterial::new(
            provider,
            credentials,
            access_token,
            refresh_token,
        ),
    ))
}

async fn hand_off_remote_revocation(
    db: &mongodb::Database,
    keys: &EncryptionKeys,
    effect_id: &str,
) -> AppResult<bool> {
    super::personal_erasure_service::provider::schedule_disconnect(db, keys, effect_id).await
}

pub(crate) fn known_remote_skip_reason(
    provider: &ProviderConfig,
    scope: oauth_revocation::RevocationScope,
    credentials: Option<&user_credentials_service::ResolvedOAuthCredentials>,
    access_token: Option<&Zeroizing<String>>,
    refresh_token: Option<&Zeroizing<String>>,
    decrypt_failed: bool,
) -> Option<&'static str> {
    if decrypt_failed {
        return Some("skipped_decrypt_failed");
    }
    let Some(config) = oauth_revocation::effective_revocation(provider) else {
        return Some("skipped_not_configured");
    };
    let has_any_token = access_token.is_some() || refresh_token.is_some();
    match config.style.as_str() {
        "rfc7009" if !has_any_token => Some("skipped_no_token"),
        "rfc7009" if config.auth == "client_id" && credentials.is_none() => {
            Some("skipped_no_credentials")
        }
        "rfc7009"
            if !matches!(
                config.auth.as_str(),
                "inherit" | "none" | "client_id" | "basic" | "post"
            ) =>
        {
            Some("skipped_unsupported_auth")
        }
        "rfc7009" => None,
        "github"
            if credentials
                .and_then(|creds| creds.client_secret.as_ref())
                .is_none() =>
        {
            Some("skipped_no_credentials")
        }
        "github" if scope == oauth_revocation::RevocationScope::Grant && access_token.is_none() => {
            Some("skipped_no_token")
        }
        "github" if !has_any_token => Some("skipped_no_token"),
        "github" => None,
        "self_bearer" if !has_any_token => Some("skipped_no_token"),
        "self_bearer" => None,
        "facebook_deauth" if scope == oauth_revocation::RevocationScope::Token => {
            Some("skipped_grant_only")
        }
        "facebook_deauth" if access_token.is_none() => Some("skipped_no_token"),
        "facebook_deauth" => None,
        _ => Some("skipped_unsupported_style"),
    }
}

pub(crate) fn aggregate_revocation_outcome(
    outcome: &oauth_revocation::RevocationOutcome,
) -> &'static str {
    let outcomes = [outcome.access.as_ref(), outcome.refresh.as_ref()];
    if outcomes.iter().all(Option::is_none) {
        return "skipped_no_token";
    }
    if outcomes
        .iter()
        .flatten()
        .any(|outcome| matches!(outcome, oauth_revocation::TokenOutcome::SendFailed))
    {
        return "send_failed";
    }
    if outcomes
        .iter()
        .flatten()
        .any(|outcome| matches!(outcome, oauth_revocation::TokenOutcome::PermanentFailure))
    {
        return "permanent_failure";
    }
    if let Some(reason) = outcomes.iter().flatten().find_map(|outcome| match outcome {
        oauth_revocation::TokenOutcome::Skipped(reason) => Some(*reason),
        _ => None,
    }) {
        return match reason {
            "no_credentials" => "skipped_no_credentials",
            "grant_only" => "skipped_grant_only",
            "unsupported_style" => "skipped_unsupported_style",
            "unsupported_auth" => "skipped_unsupported_auth",
            other => other,
        };
    }
    if outcomes
        .iter()
        .flatten()
        .all(|outcome| matches!(outcome, oauth_revocation::TokenOutcome::NotFound))
    {
        return "not_found";
    }
    "delivered"
}

pub(crate) fn token_outcome_name(outcome: &oauth_revocation::TokenOutcome) -> &'static str {
    match outcome {
        oauth_revocation::TokenOutcome::Delivered => "delivered",
        oauth_revocation::TokenOutcome::NotFound => "not_found",
        oauth_revocation::TokenOutcome::SendFailed => "send_failed",
        oauth_revocation::TokenOutcome::PermanentFailure => "permanent_failure",
        oauth_revocation::TokenOutcome::Skipped(reason) => reason,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn write_remote_audit(
    db: mongodb::Database,
    actor: &AuditActor,
    owner_id: &str,
    provider: &ProviderConfig,
    scope: oauth_revocation::RevocationScope,
    cascade_record_count: usize,
    outcome: &str,
    access_outcome: Option<&str>,
    refresh_outcome: Option<&str>,
) {
    let _ = audit_service::log_actor_event(
        db,
        actor,
        "provider_token_remote_revocation",
        Some(serde_json::json!({
            "owner_id": owner_id,
            "provider_slug": provider.slug,
            "style": oauth_revocation::effective_revocation(provider).map(|config| config.style),
            "scope": scope.as_str(),
            "cascade_record_count": cascade_record_count,
            "outcome": outcome,
            "access_outcome": access_outcome,
            "refresh_outcome": refresh_outcome,
        })),
    )
    .await;
}

/// Atomic variant of `revoke_key` used by the browser `only_if_pending`
/// cleanup path. The destructive step is gated by a single
/// `update_one` that includes `status == pending_auth` in its filter,
/// so a concurrent OAuth/device-code callback flipping the key to
/// `active` cannot be followed by a revoke. On a lost race we
/// short-circuit before touching the `UserService` or node binding.
///
/// Returns `Ok(true)` when the revoke actually happened, `Ok(false)`
/// when the credential was no longer `pending_auth` and cleanup was
/// skipped.
pub async fn revoke_key_if_pending(
    db: &mongodb::Database,
    user_id: &str,
    actor_user_id: &str,
    service_id: &str,
) -> AppResult<bool> {
    let svc = user_service_service::get_user_service(db, user_id, service_id).await?;

    // A UserService with no api_key_id can't be in `pending_auth`
    // (only credential-backed flows have that status) — report it
    // as "not pending" so the handler leaves the key alone. The
    // unconditional DELETE path still works for those, users just
    // don't get the race-free cleanup semantics they didn't need.
    let Some(ak_id) = svc.api_key_id.as_deref() else {
        return Ok(false);
    };
    let Some(api_key) = user_api_key_service::find_api_key(db, user_id, ak_id).await? else {
        return Ok(false);
    };
    if api_key.status != "pending_auth" {
        return Ok(false);
    }
    let mut edit =
        user_service_service::prepare_service_deactivation(db, user_id, actor_user_id, service_id)
            .await?;
    edit.require_api_key(ak_id);
    let context = (db, user_id, ak_id, edit);
    let flipped = super::service_history::transaction::run_send(
        db,
        &context,
        |tx, &(db, user_id, ak_id, ref edit)| {
            Box::pin(async move {
                let claim = async {
                    let Some(key) =
                        user_api_key_service::claim_api_key_if_pending(db, user_id, ak_id, tx)
                            .await?
                    else {
                        return Ok(false);
                    };
                    if let Some(provider) = key.provider_config_id.as_deref()
                        && let Some(token) =
                            find_legacy_provider_token_if_last_key(db, user_id, provider, Some(tx))
                                .await?
                    {
                        user_token_service::claim_provider_token_in_session(
                            db, user_id, &token.id, None, tx,
                        )
                        .await?;
                    }
                    edit.deactivate_in_transaction(db, tx).await?;
                    Ok(true)
                }
                .await;
                super::api_key_mutation_service::transaction_result(claim)
            })
        },
    )
    .await
    .map_err(super::api_key_mutation_service::map_transaction_error)?;
    if !flipped {
        return Ok(false);
    }
    user_service_service::cleanup_deactivated_service(db, user_id, service_id).await?;
    Ok(true)
}

fn build_key_view(
    svc: &UserService,
    ep: &UserEndpoint,
    ak: Option<&UserApiKey>,
    cat_map: &HashMap<&str, &DownstreamService>,
    app_name_map: &HashMap<String, String>,
    credential_source: user_service_service::CredentialSource,
) -> KeyView {
    let catalog_ds = svc
        .catalog_service_id
        .as_deref()
        .and_then(|id| cat_map.get(id).copied());

    let credential_binding = super::platform_key_service::binding(svc).to_string();
    let ak = if credential_binding == "platform" {
        None
    } else {
        ak
    };

    // SSH fields from catalog service
    let (
        ssh_host,
        ssh_port,
        ssh_ca_public_key,
        ssh_allowed_principals,
        ssh_certificate_ttl_minutes,
    ) = if svc.service_type == "ssh" {
        if let Some(ds) = catalog_ds {
            if let Some(ref ssh) = ds.ssh_config {
                (
                    Some(ssh.host.clone()),
                    Some(ssh.port),
                    ssh.ca_public_key.clone(),
                    Some(ssh.allowed_principals.clone()),
                    Some(ssh.certificate_ttl_minutes),
                )
            } else {
                (None, None, None, None, None)
            }
        } else {
            (None, None, None, None, None)
        }
    } else {
        (None, None, None, None, None)
    };

    let auto_connected = svc.source.as_deref() == Some(AUTO_PROVISION_SOURCE);
    let source_app_name = svc
        .source_app_id
        .as_ref()
        .and_then(|id| app_name_map.get(id).cloned());

    KeyView {
        offering_kind: catalog_ds.map(|c| c.offering_kind).unwrap_or_default(),
        inference: catalog_ds.and_then(|c| super::inference_service::view(c, None, false)),
        capabilities: catalog_ds.and_then(super::inference_service::capabilities),
        platform_key_available: false,
        platform_key_pricing: catalog_ds
            .and_then(|c| c.billing.as_ref())
            .and_then(|b| b.platform_key_pricing.as_ref())
            .map(Into::into),
        byok_pricing: catalog_ds
            .and_then(|c| c.billing.as_ref())
            .and_then(|b| b.byok_pricing.as_ref())
            .map(Into::into),
        id: svc.id.clone(),
        label: ak.map_or_else(|| ep.label.clone(), |k| k.label.clone()),
        slug: svc.slug.clone(),
        endpoint_url: ep.url.clone(),
        endpoint_id: ep.id.clone(),
        api_key_id: ak.map(|k| k.id.clone()),
        credential_binding: credential_binding.clone(),
        credential_missing: credential_binding != "platform"
            && svc.api_key_id.is_some()
            && ak.is_none(),
        credential_type: ak
            .map(|k| k.credential_type.clone())
            .unwrap_or_else(|| "none".to_string()),
        auth_method: svc.auth_method.clone(),
        auth_key_name: svc.auth_key_name.clone(),
        status: ak
            .map(|k| k.status.clone())
            .unwrap_or_else(|| "active".to_string()),
        connection_status: ak.and_then(oauth_connection_status),
        catalog_service_id: svc.catalog_service_id.clone(),
        catalog_service_slug: catalog_ds.map(|ds| ds.slug.clone()),
        catalog_service_name: catalog_ds.map(|ds| ds.name.clone()),
        icon_url: svc.icon_url.clone(),
        catalog_icon_url: None,
        node_id: svc.node_id.clone(),
        node_priority: svc.node_priority,
        service_type: svc.service_type.clone(),
        ssh_auth_mode: svc.ssh_auth_mode,
        ssh_node_keys_stale: svc.ssh_node_keys_stale,
        admin_only: svc.admin_only,
        is_active: svc.is_active,
        identity_propagation_mode: svc.identity_propagation_mode.clone(),
        identity_include_user_id: svc.identity_include_user_id,
        identity_include_email: svc.identity_include_email,
        identity_include_name: svc.identity_include_name,
        identity_jwt_audience: svc.identity_jwt_audience.clone(),
        forward_access_token: svc.forward_access_token,
        inject_delegation_token: svc.inject_delegation_token,
        delegation_token_scope: svc.delegation_token_scope.clone(),
        custom_user_agent: svc.custom_user_agent.clone(),
        default_request_headers: crate::models::default_request_header::stored_list_for_response(
            svc.default_request_headers.clone(),
        ),
        ws_frame_injections: svc.ws_frame_injections.clone(),
        auto_connected,
        source_app_id: svc.source_app_id.clone(),
        source_app_name,
        // Multi-connection identifier — None for legacy / non-OAuth keys,
        // a UUID for fresh oauth2 / device_code adds. Set straight from
        // the api_key (plaintext, no decrypt needed).
        connection_id: ak.and_then(|k| k.connection_id.clone()),
        // `oauth_client_id` is decrypted in a follow-up async pass
        // (see `enrich_view_with_oauth_client_id`) because the
        // `EncryptionKeys` operations are async and `build_key_view`
        // is intentionally sync.
        oauth_client_id: None,
        oauth_app_source: ak
            .and_then(super::oauth_app_source::from_key)
            .map(|source| source.as_str().to_owned()),
        // OAuth providers echo scopes using either spaces or commas. Normalize
        // both forms at the read boundary while preserving the raw provider
        // response in storage and the first-occurrence display order.
        granted_scopes: ak.and_then(|k| k.token_scopes.as_deref().and_then(parse_granted_scopes)),
        last_authorized_at: ak.and_then(|k| k.last_authorized_at.map(|dt| dt.to_rfc3339())),
        expires_at: ak.and_then(|k| k.expires_at.map(|dt| dt.to_rfc3339())),
        last_used_at: ak.and_then(|k| k.last_used_at.map(|dt| dt.to_rfc3339())),
        error_message: ak.and_then(|k| k.error_message.clone()),
        created_at: svc.created_at.to_rfc3339(),
        updated_at: svc.updated_at.to_rfc3339(),
        state_version: svc.state_version,
        rotation_predecessor_id: svc.rotation_predecessor_id.clone(),
        ssh_host,
        ssh_port,
        ssh_ca_public_key,
        ssh_allowed_principals,
        ssh_certificate_ttl_minutes,
        openapi_spec_url: ep.openapi_spec_url.clone(),
        recommended_skills: ep.recommended_skills.clone(),
        credential_source,
    }
}

pub(crate) fn oauth_connection_status(api_key: &UserApiKey) -> Option<String> {
    if api_key.credential_type != "oauth2" {
        return None;
    }
    if matches!(
        api_key.status.as_str(),
        "expired" | "revoked" | "failed" | "refresh_failed"
    ) {
        return Some("expired".to_string());
    }
    if api_key.status != "active" || api_key.access_token_encrypted.is_none() {
        return None;
    }
    Some(
        api_key
            .expires_at
            .map_or("active", |expires_at| {
                if expires_at <= Utc::now() && api_key.refresh_token_encrypted.is_none() {
                    "expired"
                } else {
                    "active"
                }
            })
            .to_string(),
    )
}

fn parse_granted_scopes(raw: &str) -> Option<Vec<String>> {
    let mut seen = HashSet::new();
    let scopes: Vec<String> = raw
        .split(|character: char| character == ',' || character.is_whitespace())
        .filter(|scope| !scope.is_empty())
        .filter(|scope| seen.insert(*scope))
        .map(str::to_string)
        .collect();
    (!scopes.is_empty()).then_some(scopes)
}

/// Async post-pass for `build_key_view`: decrypt
/// `UserApiKey.user_oauth_client_id_encrypted` (BYO Custom App client_id)
/// and place the plaintext on `view.oauth_client_id`.
///
/// Best-effort: on decrypt or UTF-8 failure we log and leave the field
/// `None` rather than failing the whole list response. The client_id is
/// non-secret (it appears in OAuth redirect URLs); the secret half is
/// never surfaced.
async fn enrich_view_with_oauth_client_id(
    encryption_keys: &EncryptionKeys,
    view: &mut KeyView,
    key: Option<&UserApiKey>,
) {
    let Some(key) = key else {
        return;
    };
    let Some(enc) = key.user_oauth_client_id_encrypted.as_deref() else {
        return;
    };
    match super::credential_record_service::CredentialRecord::key(key)
        .text(encryption_keys, "user_oauth_client_id_encrypted", enc)
        .await
    {
        Ok(plain) => view.oauth_client_id = Some(plain.to_string()),
        Err(_) => tracing::warn!(
            view_id = %view.id,
            "OAuth client ID is unavailable for key view"
        ),
    }
}

#[cfg(test)]
mod tests {
    use crate::services::credential_record_service::fixtures;
    mod catalog_placeholders;
    mod optional_provider_tests {
        include!("unified_key_service_optional_provider_tests.rs");
    }

    #[tokio::test]
    async fn tools_hide_only_platform_bindings_and_preserve_byok_inventory() {
        let db = crate::test_utils::connect_test_database("tool_key_inventory")
            .await
            .unwrap();
        let owner = uuid::Uuid::new_v4().to_string();
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &owner,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
        catalog.offering_kind = crate::models::downstream_service::OfferingKind::Tool;
        catalog.service_category = "internal".into();
        catalog.auth_method = "none".into();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();
        let mut byok_id = String::new();
        for binding in ["platform", "user"] {
            let endpoint_id = uuid::Uuid::new_v4().to_string();
            let id = uuid::Uuid::new_v4().to_string();
            let endpoint = crate::test_utils::test_user_endpoint(
                &endpoint_id,
                &owner,
                binding,
                "https://api.example.com",
                None,
                Some(&catalog.id),
            );
            db.collection::<crate::models::user_endpoint::UserEndpoint>(
                crate::models::user_endpoint::COLLECTION_NAME,
            )
            .insert_one(endpoint)
            .await
            .unwrap();
            let mut service = crate::test_utils::test_user_service(
                &id,
                &owner,
                binding,
                &endpoint_id,
                Some(&catalog.id),
                None,
            );
            service.credential_binding = Some(binding.into());
            service.auth_method = "bearer".into();
            db.collection::<crate::models::user_service::UserService>(
                crate::models::user_service::COLLECTION_NAME,
            )
            .insert_one(service)
            .await
            .unwrap();
            if binding == "user" {
                byok_id = id;
            }
        }
        let state = crate::test_utils::test_app_state(db.clone());
        let grants = OwnerGrants::load_for_listing(&db, &owner).await.unwrap();
        let views = list_keys_read_only_with_grants(
            &db,
            &state.encryption_keys,
            &owner,
            &grants,
            &std::collections::HashMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].id, byok_id);
        assert_eq!(
            views[0].offering_kind,
            crate::models::downstream_service::OfferingKind::Tool
        );
        assert_eq!(views[0].credential_binding, "user");
        let auth = crate::test_utils::test_auth_user(&owner);
        let axum::Json(hidden) =
            crate::handlers::keys::list_keys(axum::extract::State(state.clone()), auth.clone())
                .await
                .unwrap();
        assert_eq!(hidden.keys.len(), 1);
        assert_eq!(hidden.keys[0].id, byok_id);
        let axum::Json(included) =
            crate::handlers::keys::list_keys_with_tool_bindings(state, auth, true)
                .await
                .unwrap();
        assert_eq!(included.keys.len(), 2);
        assert!(
            included
                .keys
                .iter()
                .any(|key| key.id == byok_id && key.credential_binding == "user")
        );
        assert!(included.keys.iter().any(|key| key.offering_kind
            == crate::models::downstream_service::OfferingKind::Tool
            && key.credential_binding == "platform"));
        db.drop().await.unwrap();
    }

    use std::collections::HashMap;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use axum::{
        Json, Router,
        body::to_bytes,
        http::StatusCode,
        response::IntoResponse,
        routing::{delete, post},
    };
    use chrono::Utc;
    use futures::TryStreamExt;
    use mongodb::{
        IndexModel,
        bson::{self, doc},
        options::IndexOptions,
    };

    use super::{
        AUTO_PROVISION_SOURCE, MAX_SERVICE_SLUG_LEN, OauthClientCredentialsInput,
        OpenApiSpecUrlInput, OwnerGrants, RANDOM_SLUG_SUFFIX_LEN, SlugCollisionStrategy,
        SshCreateParams, UpdateCredentialAction, auto_provision_no_auth_services,
        auto_provision_source_id, build_key_view, classify_update_credential_action, create_key,
        derive_effective_auth, direct_credential_type_for_service,
        direct_credential_type_from_auth_method, ensure_user_api_key_for_update,
        exact_slug_conflict, generate_slug_from_label, get_key,
        identity_config_from_downstream_service, is_duplicate_reserved_service_id_app_error,
        is_duplicate_slug_app_error, list_keys, list_keys_read_only_with_grants,
        oauth_connection_status, random_slug_suffix, reconcile_provider_key_for_service_routing,
        resolve_openapi_spec_url, resolve_unique_slug, revoke_key_if_pending,
        slug_candidate_with_suffix, validate_catalog_credential,
    };
    use crate::errors::{AppError, AppResult};
    use crate::models::downstream_service::{
        COLLECTION_NAME as DOWNSTREAM_SERVICES, CredentialFieldSpec, DownstreamService,
        TokenExchangeConfig,
    };
    use crate::models::node::{COLLECTION_NAME as NODES, Node, NodeMetrics, NodeStatus};
    use crate::models::provider_config::{
        COLLECTION_NAME as PROVIDER_CONFIGS, ProviderConfig, RevocationConfig,
    };
    use crate::models::service_provider_requirement::ServiceProviderRequirement;
    use crate::models::ssh_auth_mode::SshAuthMode;
    use crate::models::user_api_key::COLLECTION_NAME as USER_API_KEYS;
    use crate::models::user_api_key::UserApiKey;
    use crate::models::user_endpoint::COLLECTION_NAME as USER_ENDPOINTS;
    use crate::models::user_endpoint::UserEndpoint;
    use crate::models::user_provider_token::{
        COLLECTION_NAME as USER_PROVIDER_TOKENS, UserProviderToken,
    };
    use crate::models::user_service::COLLECTION_NAME as USER_SERVICES;
    use crate::models::user_service::UserService;
    use crate::services::user_service_service::validate_slug;
    use crate::test_utils::{connect_test_database, test_encryption_keys};

    async fn revoke_key(
        db: &mongodb::Database,
        user_id: &str,
        actor_user_id: &str,
        service_id: &str,
    ) -> AppResult<()> {
        let actor = super::AuditActor {
            user_id: actor_user_id.to_string(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        };
        super::disconnect_credentials(
            db,
            &test_encryption_keys(),
            user_id,
            &actor,
            super::DisconnectTarget::UserService(service_id),
            super::DisconnectOptions::default(),
        )
        .await
        .map(|_| ())
    }

    async fn ensure_user_services_slug_unique_index_for_test(db: &mongodb::Database) {
        db.collection::<mongodb::bson::Document>(USER_SERVICES)
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "user_id": 1, "slug": 1 })
                    .options(
                        IndexOptions::builder()
                            .unique(true)
                            .partial_filter_expression(doc! { "is_active": true })
                            .build(),
                    )
                    .build(),
            )
            .await
            .expect("create production user_services slug uniqueness index");
    }

    fn sample_api_key(credential_type: &str) -> UserApiKey {
        UserApiKey {
            secret_context_versions: Default::default(),
            oauth_app_observation: None,
            credential_source: None,
            id: "key-1".to_string(),
            user_id: "user-1".to_string(),
            label: "Test".to_string(),
            credential_type: credential_type.to_string(),
            credential_encrypted: None,
            access_token_encrypted: None,
            refresh_token_encrypted: None,
            token_scopes: None,
            expires_at: None,
            provider_config_id: None,
            connection_id: None,
            oauth_attempt_nonce: None,
            user_oauth_client_id_encrypted: None,
            user_oauth_client_secret_encrypted: None,
            status: "active".to_string(),
            last_used_at: None,
            last_authorized_at: None,
            error_message: None,
            source: None,
            source_id: None,
            credential_epoch: 1,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn oauth_connection_health_uses_stored_status_expiry_and_refreshability() {
        let mut key = sample_api_key("oauth2");
        assert!(oauth_connection_status(&key).is_none());

        key.access_token_encrypted = Some(vec![9, 8, 7]);
        assert_eq!(oauth_connection_status(&key).as_deref(), Some("active"));

        key.status = "pending_auth".to_string();
        assert!(oauth_connection_status(&key).is_none());
        key.status = "active".to_string();

        key.expires_at = Some(Utc::now() + chrono::Duration::minutes(5));
        assert_eq!(oauth_connection_status(&key).as_deref(), Some("active"));

        key.expires_at = Some(Utc::now() - chrono::Duration::minutes(5));
        assert_eq!(oauth_connection_status(&key).as_deref(), Some("expired"));

        key.refresh_token_encrypted = Some(vec![1, 2, 3]);
        assert_eq!(oauth_connection_status(&key).as_deref(), Some("active"));

        key.status = "refresh_failed".to_string();
        assert_eq!(oauth_connection_status(&key).as_deref(), Some("expired"));

        assert!(oauth_connection_status(&sample_api_key("api_key")).is_none());
    }

    fn sample_service(auth_method: &str) -> UserService {
        UserService {
            deleted_at: None,
            created_by: None,
            last_change: None,
            id: "svc-1".to_string(),
            user_id: "user-1".to_string(),
            slug: "test".to_string(),
            endpoint_id: "ep-1".to_string(),
            api_key_id: Some("key-1".to_string()),
            credential_binding: None,
            auth_method: auth_method.to_string(),
            auth_key_name: "Authorization".to_string(),
            catalog_service_id: None,
            icon_url: None,
            node_id: None,
            node_priority: 0,
            service_type: "http".to_string(),
            ssh_auth_mode: SshAuthMode::ProxyOnly,
            admin_only: false,
            ssh_node_keys_stale: false,
            identity_propagation_mode: "none".to_string(),
            identity_include_user_id: false,
            identity_include_email: false,
            identity_include_name: false,
            identity_jwt_audience: None,
            forward_access_token: false,
            inject_delegation_token: false,
            delegation_token_scope: "llm:proxy".to_string(),
            custom_user_agent: None,
            default_request_headers: None,
            ws_frame_injections: Vec::new(),
            is_active: true,
            source_app_id: None,
            source: None,
            source_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            state_version: 1,
            rotation_predecessor_id: None,
            credential_verification: None,
        }
    }

    fn sample_endpoint() -> UserEndpoint {
        UserEndpoint {
            id: "ep-1".to_string(),
            user_id: "user-1".to_string(),
            label: "Test Endpoint".to_string(),
            url: "https://example.com".to_string(),
            catalog_service_id: None,
            openapi_spec_url: None,
            recommended_skills: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    async fn insert_provider_token(
        db: &mongodb::Database,
        user_id: &str,
        provider_id: &str,
    ) -> String {
        let now = Utc::now();
        let token_id = uuid::Uuid::new_v4().to_string();
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(UserProviderToken {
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
                        b"fixture-access-token",
                    )
                    .await,
                ),
                refresh_token_encrypted: Some(
                    fixtures::token(
                        &token_id,
                        user_id,
                        "refresh_token_encrypted",
                        b"fixture-refresh-token",
                    )
                    .await,
                ),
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
            })
            .await
            .unwrap();
        token_id
    }

    async fn insert_provider_backed_service(
        db: &mongodb::Database,
        user_id: &str,
        provider_id: &str,
        service_id: &str,
        credential_type: &str,
    ) {
        let endpoint_id = format!("ep-{service_id}");
        let api_key_id = format!("key-{service_id}");

        let mut endpoint = sample_endpoint();
        endpoint.id = endpoint_id.clone();
        endpoint.user_id = user_id.to_string();
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(endpoint)
            .await
            .unwrap();

        let mut api_key = sample_api_key(credential_type);
        api_key.id = api_key_id.clone();
        api_key.user_id = user_id.to_string();
        api_key.provider_config_id = Some(provider_id.to_string());
        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(api_key)
            .await
            .unwrap();

        let mut service = sample_service("bearer");
        service.id = service_id.to_string();
        service.user_id = user_id.to_string();
        service.slug = service_id.to_string();
        service.endpoint_id = endpoint_id;
        service.api_key_id = Some(api_key_id);
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(service)
            .await
            .unwrap();
    }

    fn sample_catalog_service() -> DownstreamService {
        DownstreamService {
            secret_context_versions: Default::default(),
            offering_kind: Default::default(),
            topics: Vec::new(),
            supplier: None,
            import_source: None,
            destination_targets: Default::default(),
            owner_user_id: None,
            recommended_skill_refs: None,
            skills_revision: 0,
            id: "cat-1".to_string(),
            name: "Catalog".to_string(),
            slug: "catalog".to_string(),
            description: None,
            base_url: "https://example.com".to_string(),
            service_type: "http".to_string(),
            visibility: "public".to_string(),
            auth_method: "header".to_string(),
            auth_key_name: "Authorization".to_string(),
            credential_encrypted: vec![],
            platform_key: None,
            auth_type: None,
            auth_scheme: None,
            openapi_spec_url: None,
            asyncapi_spec_url: None,
            streaming_supported: false,
            ssh_config: None,
            oauth_client_id: None,
            service_category: "connection".to_string(),
            requires_user_credential: true,
            is_active: true,
            deactivation_cleanup_pending_at: None,
            created_by: "system".to_string(),
            caller_token_approved_destinations: Default::default(),
            approved_private_base_url: None,
            catalog_manager_created: false,
            tools_manager_created: false,
            icon_url: None,
            tools_credential_frozen: false,
            identity_propagation_mode: "both".to_string(),
            identity_include_user_id: true,
            identity_include_email: true,
            identity_include_name: false,
            identity_include_principal: false,
            identity_include_client: false,
            identity_jwt_audience: Some("https://aud.example.com".to_string()),
            identity_token_issuer: None,
            forward_access_token: false,
            inject_delegation_token: true,
            delegation_token_scope: "proxy:* llm:status".to_string(),
            provider_config_id: None,
            homepage_url: None,
            repository_url: None,
            issues_url: None,
            capabilities: None,
            inference: None,
            git_http: None,
            concurrency_policy: None,
            inference_admin_modified: false,
            credential_verification: None,
            credential_verification_admin_modified: false,
            billing: None,
            auth_notes: None,
            known_limitations: None,
            required_permissions: None,
            examples_url: None,
            recommended_skills: None,
            custom_user_agent: None,
            default_request_headers: None,
            ws_frame_injections: Vec::new(),
            developer_app_ids: None,
            introspection_client_ids: None,
            token_exchange_config: None,
            anonymous_endpoints: Vec::new(),
            proxy_operation_policy: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn sample_spr(
        injection_method: &str,
        injection_key: Option<&str>,
    ) -> ServiceProviderRequirement {
        ServiceProviderRequirement {
            id: "spr-1".to_string(),
            service_id: "cat-1".to_string(),
            provider_config_id: "prov-1".to_string(),
            required: true,
            scopes: None,
            injection_method: injection_method.to_string(),
            injection_key: injection_key.map(String::from),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    async fn insert_user_service_slug(db: &mongodb::Database, user_id: &str, slug: &str) {
        let mut service = sample_service("bearer");
        service.id = uuid::Uuid::new_v4().to_string();
        service.user_id = user_id.to_string();
        service.slug = slug.to_string();

        db.collection::<UserService>(USER_SERVICES)
            .insert_one(&service)
            .await
            .unwrap();
    }

    async fn insert_active_node(db: &mongodb::Database, user_id: &str, node_id: &str) {
        let now = Utc::now();
        let node = Node {
            machine: None,
            machine_confirm: Default::default(),
            allow_single_user_saved_logins: false,
            id: node_id.to_string(),
            user_id: user_id.to_string(),
            name: format!("node-{node_id}"),
            status: NodeStatus::Online,
            auth_token_hash: "deadbeef".repeat(8),
            signing_secret_encrypted: None,
            signing_secret_context_version: None,
            signing_secret_hash: "feedface".repeat(8),
            last_heartbeat_at: Some(now),
            connected_at: Some(now),
            metadata: None,
            metrics: NodeMetrics::default(),
            connection_owner: None,
            is_active: true,
            created_at: now,
            updated_at: now,
        };

        db.collection::<Node>(NODES)
            .insert_one(&node)
            .await
            .unwrap();
    }

    #[test]
    fn generate_slug_from_label_is_deterministic() {
        let label = "My Cool Service 2024!!!";

        assert_eq!(generate_slug_from_label(label), "my-cool-service-2024");
        assert_eq!(
            generate_slug_from_label(label),
            generate_slug_from_label(label),
        );
    }

    #[test]
    fn generate_slug_from_label_falls_back_to_service_for_empty_inputs() {
        for label in ["", "   \t\n", "你好世界", "🔥✨"] {
            assert_eq!(generate_slug_from_label(label), "service");
        }
    }

    #[test]
    fn generate_slug_from_label_truncates_to_eighty_characters() {
        let label = "a".repeat(120);
        let slug = generate_slug_from_label(&label);

        assert_eq!(slug.len(), 80);
        assert_eq!(slug, "a".repeat(80));
    }

    #[test]
    fn derive_effective_auth_uses_spr_when_svc_is_none() {
        // Anthropic-style catalog shape: the DownstreamService stores `none`
        // and the real injection config lives on the SPR. The effective
        // tuple must come from the SPR or the proxy won't inject the
        // caller's credential.
        let mut svc = sample_catalog_service();
        svc.auth_method = "none".to_string();
        svc.auth_key_name = "".to_string();

        let spr = sample_spr("header", Some("x-api-key"));
        let (method, key) = derive_effective_auth(&svc, Some(&spr));

        assert_eq!(method, "header");
        assert_eq!(key, "x-api-key");
    }

    #[test]
    fn derive_effective_auth_preserves_non_none_svc_fields() {
        // If the catalog already carries explicit auth config, the SPR
        // does not override. Avoids double-derivation for services that
        // don't use the provider-delegated pattern.
        let mut svc = sample_catalog_service();
        svc.auth_method = "bearer".to_string();
        svc.auth_key_name = "Authorization".to_string();

        let spr = sample_spr("header", Some("x-api-key"));
        let (method, key) = derive_effective_auth(&svc, Some(&spr));

        assert_eq!(method, "bearer");
        assert_eq!(key, "Authorization");
    }

    #[test]
    fn derive_effective_auth_falls_back_to_none_when_no_spr() {
        let mut svc = sample_catalog_service();
        svc.auth_method = "none".to_string();
        svc.auth_key_name = "".to_string();

        let (method, key) = derive_effective_auth(&svc, None);

        assert_eq!(method, "none");
        // No SPR, empty catalog -> Authorization is the safe default the
        // build_catalog_entry logic also picks.
        assert_eq!(key, "Authorization");
    }

    #[test]
    fn derive_effective_auth_defaults_key_when_spr_has_no_injection_key() {
        let mut svc = sample_catalog_service();
        svc.auth_method = "none".to_string();
        svc.auth_key_name = "".to_string();

        let spr = sample_spr("bearer", None);
        let (method, key) = derive_effective_auth(&svc, Some(&spr));

        assert_eq!(method, "bearer");
        assert_eq!(key, "Authorization");
    }

    #[tokio::test]
    async fn resolve_unique_slug_keeps_base_when_available() {
        let Some(db) = connect_test_database("unified_key_slug").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();

        let resolved = resolve_unique_slug(
            &db,
            &user_id,
            "clean-service",
            SlugCollisionStrategy::AutoDisambiguate,
        )
        .await
        .unwrap();

        assert_eq!(resolved, "clean-service");
    }

    #[tokio::test]
    async fn resolve_unique_slug_uses_small_numeric_suffixes_before_randomness() {
        let Some(db) = connect_test_database("unified_key_slug").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        insert_user_service_slug(&db, &user_id, "clean-service").await;
        insert_user_service_slug(&db, &user_id, "clean-service-2").await;

        let resolved = resolve_unique_slug(
            &db,
            &user_id,
            "clean-service",
            SlugCollisionStrategy::AutoDisambiguate,
        )
        .await
        .unwrap();

        assert_eq!(resolved, "clean-service-3");
    }

    #[tokio::test]
    async fn resolve_unique_slug_falls_back_to_random_suffix_after_nine() {
        let Some(db) = connect_test_database("unified_key_slug").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        insert_user_service_slug(&db, &user_id, "clean-service").await;
        for suffix in 2..=9 {
            insert_user_service_slug(&db, &user_id, &format!("clean-service-{suffix}")).await;
        }

        let resolved = resolve_unique_slug(
            &db,
            &user_id,
            "clean-service",
            SlugCollisionStrategy::AutoDisambiguate,
        )
        .await
        .unwrap();

        let random_suffix = resolved
            .strip_prefix("clean-service-")
            .expect("random suffix should preserve the base slug");
        assert_eq!(random_suffix.len(), 4);
        assert!(
            random_suffix
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        );
        assert!(resolved.len() <= 80);
    }

    #[tokio::test]
    async fn resolve_unique_slug_rejects_taken_user_supplied_slug() {
        let Some(db) = connect_test_database("unified_key_slug").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        insert_user_service_slug(&db, &user_id, "clean-service").await;

        let err = resolve_unique_slug(
            &db,
            &user_id,
            "clean-service",
            SlugCollisionStrategy::PreserveExact,
        )
        .await
        .expect_err("duplicate user-provided slug should conflict");

        assert!(matches!(
            err,
            AppError::Conflict(message) if message == "Service slug 'clean-service' is already in use"
        ));
    }

    #[tokio::test]
    async fn resolve_unique_slug_sanitizes_legacy_base_for_auto_disambiguate() {
        let Some(db) = connect_test_database("unified_key_slug").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();

        let resolved = resolve_unique_slug(
            &db,
            &user_id,
            "legacy--slug",
            SlugCollisionStrategy::AutoDisambiguate,
        )
        .await
        .unwrap();

        validate_slug(&resolved).expect("sanitized slug should validate");
        assert!(!resolved.contains("--"));
    }

    #[tokio::test]
    async fn resolve_unique_slug_rejects_invalid_base_for_preserve_exact() {
        let Some(db) = connect_test_database("unified_key_slug").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();

        let err = resolve_unique_slug(
            &db,
            &user_id,
            "bad--slug",
            SlugCollisionStrategy::PreserveExact,
        )
        .await
        .expect_err("invalid exact slug should fail validation");

        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn create_key_recovers_from_concurrent_service_slug_race() {
        let Some(db) = connect_test_database("unified_key_slug_race").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };
        ensure_user_services_slug_unique_index_for_test(&db).await;

        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let (left, right) = tokio::join!(
            create_key(
                &db,
                &encryption_keys,
                &user_id,
                &user_id,
                None,
                Some("https://127.0.0.1"),
                "secret-token",
                "Race Service",
                None,
                Some("bearer"),
                Some("Authorization"),
                None,
                None,
                None,
                OpenApiSpecUrlInput::Inherit,
                None,
                false,
                OauthClientCredentialsInput::None,
                false,
            ),
            create_key(
                &db,
                &encryption_keys,
                &user_id,
                &user_id,
                None,
                Some("https://127.0.0.1"),
                "secret-token",
                "Race Service",
                None,
                Some("bearer"),
                Some("Authorization"),
                None,
                None,
                None,
                OpenApiSpecUrlInput::Inherit,
                None,
                false,
                OauthClientCredentialsInput::None,
                false,
            )
        );

        let left = left.expect("left create should succeed");
        let right = right.expect("right create should succeed");

        assert_ne!(left.service.slug, right.service.slug);
        validate_slug(&left.service.slug).expect("left slug should validate");
        validate_slug(&right.service.slug).expect("right slug should validate");
    }

    #[tokio::test]
    async fn create_key_allows_same_ssh_label_for_different_users() {
        let Some(db) = connect_test_database("unified_key_ssh_slug_scope").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };

        let encryption_keys = test_encryption_keys();
        let user_a = uuid::Uuid::new_v4().to_string();
        let user_b = uuid::Uuid::new_v4().to_string();
        let node_a = uuid::Uuid::new_v4().to_string();
        let node_b = uuid::Uuid::new_v4().to_string();
        insert_active_node(&db, &user_a, &node_a).await;
        insert_active_node(&db, &user_b, &node_b).await;

        let created_a = create_key(
            &db,
            &encryption_keys,
            &user_a,
            &user_a,
            None,
            None,
            "",
            "Shared Label",
            None,
            None,
            None,
            Some(&node_a),
            Some(SshCreateParams {
                host: "server-a.example.com",
                port: 22,
                certificate_auth: true,
                ssh_auth_mode: crate::models::ssh_auth_mode::SshAuthMode::Cert,
                principals: vec!["ubuntu".to_string()],
                certificate_ttl_minutes: 60,
            }),
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .expect("user A SSH create should succeed");

        let created_b = create_key(
            &db,
            &encryption_keys,
            &user_b,
            &user_b,
            None,
            None,
            "",
            "Shared Label",
            None,
            None,
            None,
            Some(&node_b),
            Some(SshCreateParams {
                host: "server-b.example.com",
                port: 22,
                certificate_auth: true,
                ssh_auth_mode: crate::models::ssh_auth_mode::SshAuthMode::Cert,
                principals: vec!["ubuntu".to_string()],
                certificate_ttl_minutes: 60,
            }),
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .expect("user B SSH create should succeed");

        assert_eq!(created_a.service.slug, "shared-label");
        assert_eq!(created_b.service.slug, "shared-label");
        validate_slug(&created_a.service.slug).expect("user A slug should validate");
        validate_slug(&created_b.service.slug).expect("user B slug should validate");

        let ds_a_id = created_a
            .service
            .catalog_service_id
            .as_deref()
            .expect("SSH service should keep a backing downstream_service id");
        let ds_b_id = created_b
            .service
            .catalog_service_id
            .as_deref()
            .expect("SSH service should keep a backing downstream_service id");
        let ds_a = db
            .collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
            .find_one(doc! { "_id": ds_a_id })
            .await
            .unwrap()
            .expect("user A downstream_service should exist");
        let ds_b = db
            .collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
            .find_one(doc! { "_id": ds_b_id })
            .await
            .unwrap()
            .expect("user B downstream_service should exist");

        assert_eq!(ds_a.slug, format!("_ssh_{}", ds_a.id));
        assert_eq!(ds_b.slug, format!("_ssh_{}", ds_b.id));
        assert_ne!(ds_a.slug, ds_b.slug);

        let owner_service_a = crate::services::user_service_service::find_by_catalog_service_id(
            &db, &user_a, ds_a_id,
        )
        .await
        .unwrap()
        .expect("user A lookup by backing downstream_service should exist");
        let owner_service_b = crate::services::user_service_service::find_by_catalog_service_id(
            &db, &user_b, ds_b_id,
        )
        .await
        .unwrap()
        .expect("user B lookup by backing downstream_service should exist");
        assert_eq!(owner_service_a.slug, "shared-label");
        assert_eq!(owner_service_b.slug, "shared-label");
    }

    #[tokio::test]
    async fn catalog_connection_paths_require_current_access() {
        use crate::services::{assistant_connection_service, connect_link_service, mcp_service};
        use crate::test_utils::{connect_transaction_test_database, test_user_service};

        let db = connect_transaction_test_database("catalog_connection_access").await;
        let actor = uuid::Uuid::new_v4().to_string();
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &actor,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let keys = test_encryption_keys();
        let nodes = crate::services::node_ws_manager::NodeWsManager::new(30, 100);
        let mut catalog = sample_catalog_service();
        catalog.visibility = "private".into();
        catalog.service_category = "internal".into();
        catalog.requires_user_credential = false;
        catalog.auth_method = "none".into();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        auto_provision_no_auth_services(&db, &actor).await.unwrap();
        let connections = db.collection::<UserService>(USER_SERVICES);
        assert_eq!(
            connections
                .count_documents(doc! {"user_id": &actor})
                .await
                .unwrap(),
            0
        );
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(crate::test_utils::test_user_endpoint(
                "endpoint",
                &actor,
                "Existing",
                &catalog.base_url,
                None,
                Some(&catalog.id),
            ))
            .await
            .unwrap();
        connections
            .insert_one(test_user_service(
                "existing",
                &actor,
                "existing",
                "endpoint",
                Some(&catalog.id),
                None,
            ))
            .await
            .unwrap();

        let unified = create_catalog_key(&db, &keys, &actor, &catalog.slug, "Catalog").await;
        let hosted = connect_link_service::create(
            &db,
            connect_link_service::CreateInput {
                user_id: actor.clone(),
                service_slug: catalog.slug.clone(),
                use_platform_key: None,
                scopes: vec![],
                label: None,
                endpoint_url: None,
                requested_by: None,
                callback_url: None,
                ttl_secs: None,
                oauth_client_id: None,
                assistant_intent_locked: false,
            },
        )
        .await;
        let mcp = mcp_service::connect_service(
            &db,
            &keys,
            &nodes,
            &actor,
            &catalog.id,
            None,
            None,
            "https://example.test",
            None,
            &[],
        )
        .await;
        let assistant =
            assistant_connection_service::resolve_catalog(&db, &actor, Some(&catalog.id), None)
                .await;
        let existing =
            crate::services::proxy_service::read_connection_authority(&db, &actor, "existing")
                .await;
        let errors = [
            unified.err(),
            hosted.err(),
            mcp.err(),
            assistant.err(),
            existing.err(),
        ];
        let outcomes = errors
            .each_ref()
            .map(|err| err.as_ref().map(AppError::error_code));
        assert!(
            errors
                .iter()
                .all(|err| matches!(err, Some(AppError::NotFound(_)))),
            "unified, hosted, MCP, assistant, existing connection error codes: {outcomes:?}"
        );
        assert_eq!(
            connections
                .count_documents(doc! {"user_id": &actor})
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn create_key_uses_explicit_slug_override_for_catalog_services() {
        let Some(db) = connect_test_database("unified_key_service").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };

        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("catalog-{}", uuid::Uuid::new_v4());

        db.collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
            .insert_one(&catalog)
            .await
            .unwrap();

        let created = create_key(
            &db,
            &encryption_keys,
            &user_id,
            &user_id,
            Some(&catalog.slug),
            None,
            "secret-token",
            "Catalog Service",
            Some("explicit-slug"),
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        assert_eq!(created.service.slug, "explicit-slug");
    }

    #[tokio::test]
    async fn create_key_persists_user_label_on_no_auth_catalog_service() {
        // Regression for issue #429. The catalog branch used to seed
        // `UserEndpoint.label` with `svc.name` (the catalog default)
        // instead of the user-supplied `label`. For no-auth services
        // there is no `UserApiKey` to mask this, so `build_key_view`'s
        // endpoint-label fallback surfaced the wrong value in the
        // wizard's success page and in `nyxid service list`.
        let Some(db) = connect_test_database("ukey_label_429").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };

        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("noauth-{}", uuid::Uuid::new_v4());
        catalog.name = "Catalog Default Name".to_string();
        catalog.auth_method = "none".to_string();
        catalog.requires_user_credential = false;

        db.collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
            .insert_one(&catalog)
            .await
            .unwrap();

        let custom_label = "User Custom Label";
        let created = create_key(
            &db,
            &encryption_keys,
            &user_id,
            &user_id,
            Some(&catalog.slug),
            None,
            "",
            custom_label,
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        assert!(
            created.api_key.is_none(),
            "no-auth catalog flow should skip UserApiKey creation"
        );
        assert_eq!(
            created.endpoint.label, custom_label,
            "user-supplied label must persist on UserEndpoint (issue #429)"
        );
    }

    #[tokio::test]
    async fn revoke_key_hard_deletes_backing_endpoint_and_api_key() {
        let Some(db) = connect_test_database("unified_key_service").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };

        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let created = create_key(
            &db,
            &encryption_keys,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "secret-token",
            "Custom Service",
            Some("custom-service"),
            Some("bearer"),
            Some("Authorization"),
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        revoke_key(&db, &user_id, &user_id, &created.service.id)
            .await
            .unwrap();

        let api_key_count = db
            .collection::<mongodb::bson::Document>(USER_API_KEYS)
            .count_documents(doc! { "_id": &created.api_key.as_ref().unwrap().id })
            .await
            .unwrap();
        let endpoint_count = db
            .collection::<mongodb::bson::Document>(USER_ENDPOINTS)
            .count_documents(doc! { "_id": &created.endpoint.id })
            .await
            .unwrap();
        let service = db
            .collection::<mongodb::bson::Document>(USER_SERVICES)
            .find_one(doc! { "_id": &created.service.id })
            .await
            .unwrap()
            .unwrap();

        assert_eq!(api_key_count, 0);
        assert_eq!(endpoint_count, 0);
        assert!(!service.get_bool("is_active").unwrap());
    }

    #[tokio::test]
    async fn revoke_key_soft_revokes_provider_token_after_last_provider_key() {
        let Some(db) = connect_test_database("unified_key_service_provider_revoke").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let token_id = insert_provider_token(&db, &user_id, &provider_id).await;
        insert_provider_backed_service(&db, &user_id, &provider_id, "svc-1", "oauth2").await;
        insert_provider_backed_service(&db, &user_id, &provider_id, "svc-2", "oauth2").await;

        revoke_key(&db, &user_id, &user_id, "svc-1").await.unwrap();
        let token_after_first_delete = db
            .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .find_one(doc! { "_id": &token_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(token_after_first_delete.status, "active");

        revoke_key(&db, &user_id, &user_id, "svc-2").await.unwrap();
        let token_after_second_delete = db
            .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .find_one(doc! { "_id": &token_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(token_after_second_delete.status, "revoked");
    }

    #[tokio::test]
    async fn revoke_key_ignores_node_managed_keys_when_cascading_provider_token() {
        let Some(db) = connect_test_database("unified_key_service_node_managed_revoke").await
        else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let provider_id = uuid::Uuid::new_v4().to_string();
        let token_id = insert_provider_token(&db, &user_id, &provider_id).await;
        insert_provider_backed_service(&db, &user_id, &provider_id, "central-svc", "oauth2").await;
        insert_provider_backed_service(
            &db,
            &user_id,
            &provider_id,
            "node-managed-svc",
            "node_managed",
        )
        .await;

        revoke_key(&db, &user_id, &user_id, "central-svc")
            .await
            .unwrap();
        let token_after_delete = db
            .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .find_one(doc! { "_id": &token_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(token_after_delete.status, "revoked");
    }

    #[tokio::test]
    async fn create_key_with_missing_node_fails_before_inserting_resources() {
        let Some(db) = connect_test_database("unified_key_service").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };

        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let err = create_key(
            &db,
            &encryption_keys,
            &user_id,
            &user_id,
            None,
            Some("https://api.example.com"),
            "",
            "Node Routed Service",
            Some("node-routed-service"),
            Some("bearer"),
            Some("Authorization"),
            Some("missing-node"),
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .err()
        .expect("missing node should fail");

        let AppError::NodeNotFound(message) = &err else {
            panic!("expected NodeNotFound, got {err}");
        };
        assert!(message.contains("stored node ID may be stale"));
        assert!(message.contains("re-registered"));
        assert!(message.contains("nyxid node list"));

        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body = to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("read error response body");
        let json: serde_json::Value =
            serde_json::from_slice(&body).expect("deserialize error response body");
        assert_eq!(json["error"], "node_not_found");
        assert_eq!(json["error_code"], 8000);
        assert_eq!(
            json["message"],
            "Node not found: missing-node; the stored node ID may be stale if the node was \
             deleted or re-registered (for example, after a restore). Re-run node registration \
             or pass the current node ID from 'nyxid node list'."
        );

        let endpoint_count = db
            .collection::<mongodb::bson::Document>(USER_ENDPOINTS)
            .count_documents(doc! { "user_id": &user_id })
            .await
            .unwrap();
        let api_key_count = db
            .collection::<mongodb::bson::Document>(USER_API_KEYS)
            .count_documents(doc! { "user_id": &user_id })
            .await
            .unwrap();
        let service_count = db
            .collection::<mongodb::bson::Document>(USER_SERVICES)
            .count_documents(doc! { "user_id": &user_id })
            .await
            .unwrap();

        assert_eq!(endpoint_count, 0);
        assert_eq!(api_key_count, 0);
        assert_eq!(service_count, 0);
    }

    #[tokio::test]
    async fn create_key_rejects_header_auth_with_empty_auth_key_name_before_writes() {
        let Some(db) = connect_test_database("unified_key_empty_header_auth_key").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };

        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let err = create_key(
            &db,
            &encryption_keys,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "secret-token",
            "Header Service",
            Some("header-service"),
            Some("header"),
            Some(""),
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .err()
        .expect("empty header auth_key_name should fail");

        assert!(matches!(
            err,
            AppError::ValidationError(message)
                if message.contains("auth_method is 'header'")
        ));

        let endpoint_count = db
            .collection::<mongodb::bson::Document>(USER_ENDPOINTS)
            .count_documents(doc! { "user_id": &user_id })
            .await
            .unwrap();
        let api_key_count = db
            .collection::<mongodb::bson::Document>(USER_API_KEYS)
            .count_documents(doc! { "user_id": &user_id })
            .await
            .unwrap();
        let service_count = db
            .collection::<mongodb::bson::Document>(USER_SERVICES)
            .count_documents(doc! { "user_id": &user_id })
            .await
            .unwrap();

        assert_eq!(endpoint_count, 0);
        assert_eq!(api_key_count, 0);
        assert_eq!(service_count, 0);
    }

    #[test]
    fn resolve_spec_inherit_uses_catalog_default_for_http_services() {
        let out = resolve_openapi_spec_url(
            &OpenApiSpecUrlInput::Inherit,
            false,
            Some("https://catalog.example/openapi.json"),
        );
        assert_eq!(out.as_deref(), Some("https://catalog.example/openapi.json"));
    }

    #[test]
    fn resolve_spec_clear_opts_out_even_when_catalog_has_default() {
        // Regression: P3 finding -- empty-string opt-out used to fall back
        // to the catalog default because `""` was normalised to `None` before
        // the inheritance lookup.
        let out = resolve_openapi_spec_url(
            &OpenApiSpecUrlInput::Clear,
            false,
            Some("https://catalog.example/openapi.json"),
        );
        assert_eq!(out, None);
    }

    #[test]
    fn resolve_spec_set_overrides_catalog_default() {
        let out = resolve_openapi_spec_url(
            &OpenApiSpecUrlInput::Set("https://user.example/spec.json"),
            false,
            Some("https://catalog.example/openapi.json"),
        );
        assert_eq!(out.as_deref(), Some("https://user.example/spec.json"));
    }

    #[test]
    fn resolve_spec_set_trims_whitespace() {
        let out = resolve_openapi_spec_url(
            &OpenApiSpecUrlInput::Set("  https://user.example/spec.json  "),
            false,
            None,
        );
        assert_eq!(out.as_deref(), Some("https://user.example/spec.json"));
    }

    #[test]
    fn resolve_spec_ssh_catalog_always_none() {
        // Regression: P3 finding -- SSH catalog services could persist a
        // user-supplied or catalog-inherited spec URL even though they have
        // no OpenAPI surface and the frontend hides the field.
        assert_eq!(
            resolve_openapi_spec_url(
                &OpenApiSpecUrlInput::Set("https://user.example/spec.json"),
                true,
                Some("https://catalog.example/openapi.json"),
            ),
            None
        );
        assert_eq!(
            resolve_openapi_spec_url(
                &OpenApiSpecUrlInput::Inherit,
                true,
                Some("https://catalog.example/openapi.json"),
            ),
            None
        );
    }

    #[test]
    fn resolve_spec_custom_http_no_catalog_default() {
        // Custom HTTP path: Inherit and Clear both collapse to None because
        // there is no catalog entry to inherit from.
        assert_eq!(
            resolve_openapi_spec_url(&OpenApiSpecUrlInput::Inherit, false, None),
            None
        );
        assert_eq!(
            resolve_openapi_spec_url(&OpenApiSpecUrlInput::Clear, false, None),
            None
        );
        assert_eq!(
            resolve_openapi_spec_url(
                &OpenApiSpecUrlInput::Set("https://user.example/spec.json"),
                false,
                None,
            )
            .as_deref(),
            Some("https://user.example/spec.json"),
        );
    }

    #[test]
    fn infers_direct_credential_type_from_auth_method() {
        assert_eq!(
            direct_credential_type_from_auth_method("bearer"),
            Some("bearer")
        );
        assert_eq!(
            direct_credential_type_from_auth_method("basic"),
            Some("basic")
        );
        assert_eq!(
            direct_credential_type_from_auth_method("header"),
            Some("api_key")
        );
        assert_eq!(
            direct_credential_type_from_auth_method("query"),
            Some("api_key")
        );
        assert_eq!(direct_credential_type_from_auth_method("none"), None);
    }

    #[test]
    fn restores_custom_node_managed_service_to_auth_specific_type() {
        let key = sample_api_key("node_managed");
        let service = sample_service("bearer");
        assert_eq!(
            direct_credential_type_for_service(&key, &service, None),
            Some("bearer")
        );
    }

    // --- classify_update_credential_action (NyxID#418, #419) ---

    #[test]
    fn classify_does_nothing_when_caller_omits_credential_and_auth_method() {
        // Bare `PUT /keys/:id` with only node_id or label fields should leave
        // the credential plane untouched.
        let action = classify_update_credential_action("none", false, None, None, None, false);
        assert_eq!(action, UpdateCredentialAction::Nothing);

        let action =
            classify_update_credential_action("bearer", true, Some("bearer"), None, None, false);
        assert_eq!(action, UpdateCredentialAction::Nothing);
    }

    #[test]
    fn classify_provisions_on_upgrade_from_none_with_credential() {
        // NyxID#419 repro: service created with `auth_method: none`, PUT
        // upgrades to bearer with credential supplied in the same body.
        let action = classify_update_credential_action(
            "none",
            false,
            None,
            Some("bearer"),
            Some("secret-token"),
            false,
        );
        assert_eq!(
            action,
            UpdateCredentialAction::Provision {
                credential_type: "bearer",
                credential: "secret-token",
            }
        );
    }

    #[test]
    fn classify_provisions_node_managed_when_upgrade_targets_node_without_credential() {
        // HA add-on flow: the add-on POSTs `auth_method: none` to reserve
        // the slug, then PUTs to bind a node + bearer. Credential lives on
        // the node (pushed via `nyxid node credentials add` locally), so
        // the server creates a `node_managed` record.
        let action =
            classify_update_credential_action("none", false, None, Some("bearer"), None, true);
        assert_eq!(
            action,
            UpdateCredentialAction::Provision {
                credential_type: "node_managed",
                credential: "",
            }
        );
    }

    #[test]
    fn classify_rejects_direct_upgrade_without_credential_or_node() {
        // Pure direct routing upgrade with no credential and no node is
        // ambiguous — reject instead of silently creating an unusable record.
        let action =
            classify_update_credential_action("none", false, None, Some("bearer"), None, false);
        match action {
            UpdateCredentialAction::Reject(msg) => {
                assert!(msg.contains("Credential is required"));
            }
            other => panic!("expected Reject, got {other:?}"),
        }
    }

    #[test]
    fn classify_rejects_credential_while_auth_method_stays_none() {
        // Caller supplied a credential but didn't set auth_method — the
        // resulting record would never be injected into proxy calls.
        // Fail loudly so callers can't end up with credentials on a
        // `auth_method: none` service.
        let action =
            classify_update_credential_action("none", false, None, None, Some("secret"), false);
        match action {
            UpdateCredentialAction::Reject(msg) => {
                assert!(msg.contains("auth_method"));
            }
            other => panic!("expected Reject, got {other:?}"),
        }
    }

    #[test]
    fn classify_rejects_credential_write_when_service_still_auth_method_none() {
        // Second Codex review P2: a service can hold an `api_key_id` after
        // being downgraded back to `auth_method: none` (the handler doesn't
        // unlink). A later PUT that only supplies `credential` would
        // otherwise rotate/promote silently, storing an unusable secret
        // because the proxy skips injection for no-auth services.
        let action = classify_update_credential_action(
            "none",
            true,
            Some("bearer"),
            None,
            Some("new-secret"),
            false,
        );
        match action {
            UpdateCredentialAction::Reject(msg) => {
                assert!(msg.contains("auth_method"));
            }
            other => panic!("expected Reject, got {other:?}"),
        }
    }

    #[test]
    fn classify_rotates_credential_on_existing_direct_api_key() {
        // Standard "rotate the stored bearer" flow on a service that already
        // had a direct credential — mirrors `PUT /api-keys/external/:id`.
        let action = classify_update_credential_action(
            "bearer",
            true,
            Some("bearer"),
            None,
            Some("new-secret"),
            false,
        );
        assert_eq!(
            action,
            UpdateCredentialAction::Rotate {
                credential: "new-secret",
            }
        );
    }

    #[test]
    fn classify_promotes_node_managed_api_key_when_caller_supplies_credential() {
        // Codex review P1.2: existing node-routed service backed by a
        // `node_managed` record. Supplying a fresh credential via PUT must
        // promote the record to a direct type so the new value is actually
        // stored — `update_api_key` refuses node_managed rotations outright.
        let action = classify_update_credential_action(
            "bearer",
            true,
            Some("node_managed"),
            None,
            Some("rotated-secret"),
            true,
        );
        assert_eq!(
            action,
            UpdateCredentialAction::Promote {
                credential_type: "bearer",
                credential: "rotated-secret",
            }
        );
    }

    #[test]
    fn classify_promote_uses_auth_method_for_target_type_when_upgrade_accompanies_rotation() {
        // If the caller also changes auth_method in the same PUT, promote
        // to the target auth_method's direct type rather than the current.
        let action = classify_update_credential_action(
            "bearer",
            true,
            Some("node_managed"),
            Some("basic"),
            Some("basic-auth-string"),
            true,
        );
        assert_eq!(
            action,
            UpdateCredentialAction::Promote {
                credential_type: "basic",
                credential: "basic-auth-string",
            }
        );
    }

    #[test]
    fn classify_rejects_empty_string_credential() {
        // Blank rotations are an explicit error now (twenty-second-round
        // Codex P2). Previously they were collapsed to `None` and could
        // even provision a `node_managed` placeholder on upgrades — that
        // made it look like a rotation succeeded while the old secret
        // stayed in effect. Omit the field to leave the stored value
        // unchanged; send a non-empty value to rotate.
        let action = classify_update_credential_action(
            "bearer",
            true,
            Some("bearer"),
            None,
            Some(""),
            false,
        );
        match action {
            UpdateCredentialAction::Reject(msg) => assert!(msg.contains("must not be empty")),
            other => panic!("expected Reject, got {other:?}"),
        }

        let action =
            classify_update_credential_action("none", false, None, Some("bearer"), Some(""), true);
        match action {
            UpdateCredentialAction::Reject(msg) => assert!(msg.contains("must not be empty")),
            other => panic!("expected Reject, got {other:?}"),
        }
    }

    #[test]
    fn classify_rejects_upgrade_when_node_id_explicitly_cleared_without_credential() {
        // Caller sends `{"auth_method": "bearer", "node_id": ""}` — the
        // effective node is None after the update, so the classifier must
        // see `effective_node_id_is_set = false` and reject when credential
        // is also missing. This test pins the caller's responsibility to
        // compute `effective_node_id_is_set` from the empty-clears-set-keeps
        // three-state mapping before calling the classifier.
        let action =
            classify_update_credential_action("none", false, None, Some("bearer"), None, false);
        match action {
            UpdateCredentialAction::Reject(_) => {}
            other => panic!("expected Reject, got {other:?}"),
        }
    }

    #[test]
    fn classify_header_auth_uses_api_key_credential_type() {
        // `auth_method: "header"` and `"query"` fall through the default
        // branch and should produce a generic `"api_key"` credential_type —
        // matches the existing custom-HTTP create path.
        let action = classify_update_credential_action(
            "none",
            false,
            None,
            Some("header"),
            Some("xoxb-secret"),
            false,
        );
        assert_eq!(
            action,
            UpdateCredentialAction::Provision {
                credential_type: "api_key",
                credential: "xoxb-secret",
            }
        );
    }

    /// Regression guard for NyxID#356: `service update --endpoint-url`
    /// reflects immediately in both `service show` (GET /keys/:id) and
    /// `service list` (GET /keys). Both handler paths funnel through
    /// `build_key_view` and derive `endpoint_url` from `UserEndpoint.url`.
    /// This test pins that invariant: given one `UserEndpoint`, both call
    /// sites -- the list batch path (which builds a shared `cat_map` over
    /// many services) and the single-key path (which builds a one-entry
    /// map) -- must produce the same `endpoint_url`. If someone changes
    /// one path to source from a different field (e.g., a cached value on
    /// `UserService`), this test fails.
    #[test]
    fn build_key_view_endpoint_url_is_consistent_between_list_and_show() {
        let service = sample_service("bearer");
        let api_key = sample_api_key("bearer");
        let endpoint = UserEndpoint {
            id: "ep-1".to_string(),
            user_id: "user-1".to_string(),
            label: "Updated label".to_string(),
            url: "https://new.example.com/v2".to_string(),
            catalog_service_id: None,
            openapi_spec_url: None,
            recommended_skills: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        // Show path: per-service one-entry cat_map.
        let show_view = build_key_view(
            &service,
            &endpoint,
            Some(&api_key),
            &HashMap::new(),
            &HashMap::new(),
            crate::services::user_service_service::CredentialSource::Personal,
        );

        // List path: batch-built shared cat_map (same function, same inputs).
        let shared_cat_map: HashMap<&str, &crate::models::downstream_service::DownstreamService> =
            HashMap::new();
        let shared_app_map: HashMap<String, String> = HashMap::new();
        let list_view = build_key_view(
            &service,
            &endpoint,
            Some(&api_key),
            &shared_cat_map,
            &shared_app_map,
            crate::services::user_service_service::CredentialSource::Personal,
        );

        assert_eq!(list_view.endpoint_url, show_view.endpoint_url);
        assert_eq!(list_view.endpoint_url, "https://new.example.com/v2");
        assert_eq!(list_view.endpoint_id, show_view.endpoint_id);
        // Label also flows from the same source on both paths (the api_key's
        // label when present, else the endpoint label). Pin both.
        assert_eq!(list_view.label, show_view.label);
    }

    #[test]
    fn oauth_app_metadata_key_view_exposes_observed_modern_oauth() {
        let service = sample_service("oauth2");
        let mut key = sample_api_key("oauth2");
        key.connection_id = Some("connection".into());
        key.provider_config_id = Some("provider".into());
        key.access_token_encrypted = Some(vec![1]);
        key.oauth_app_observation = Some(
            super::super::oauth_app_source::OAuthAppSource::Platform
                .observation(key.credential_epoch),
        );
        let view = build_key_view(
            &service,
            &sample_endpoint(),
            Some(&key),
            &HashMap::new(),
            &HashMap::new(),
            crate::services::user_service_service::CredentialSource::Personal,
        );
        assert_eq!(view.oauth_app_source.as_deref(), Some("platform"));
        assert!(view.oauth_client_id.is_none());
    }

    /// Companion guard: when the service has no api key (auto-provisioned
    /// no-auth), the label falls back to the endpoint label. If a caller
    /// later updates the endpoint label, both paths must reflect the new
    /// value since they both read from `UserEndpoint.label`.
    #[test]
    fn build_key_view_label_fallback_is_consistent_between_list_and_show() {
        let mut service = sample_service("none");
        service.api_key_id = None;
        let endpoint = UserEndpoint {
            id: "ep-1".to_string(),
            user_id: "user-1".to_string(),
            label: "Renamed endpoint".to_string(),
            url: "https://svc.example.com".to_string(),
            catalog_service_id: None,
            openapi_spec_url: None,
            recommended_skills: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let show_view = build_key_view(
            &service,
            &endpoint,
            None,
            &HashMap::new(),
            &HashMap::new(),
            crate::services::user_service_service::CredentialSource::Personal,
        );
        let list_view = build_key_view(
            &service,
            &endpoint,
            None,
            &HashMap::new(),
            &HashMap::new(),
            crate::services::user_service_service::CredentialSource::Personal,
        );

        assert_eq!(list_view.label, "Renamed endpoint");
        assert_eq!(list_view.label, show_view.label);
        assert_eq!(list_view.endpoint_url, show_view.endpoint_url);
    }

    #[test]
    fn build_key_view_uses_endpoint_label_for_no_auth_services() {
        let mut service = sample_service("none");
        service.api_key_id = None;
        service.source = Some(AUTO_PROVISION_SOURCE.to_string());

        let endpoint = UserEndpoint {
            id: "ep-1".to_string(),
            user_id: "user-1".to_string(),
            label: "Public service".to_string(),
            url: "https://example.com".to_string(),
            catalog_service_id: Some("cat-1".to_string()),
            openapi_spec_url: None,
            recommended_skills: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let view = build_key_view(
            &service,
            &endpoint,
            None,
            &HashMap::new(),
            &HashMap::new(),
            crate::services::user_service_service::CredentialSource::Personal,
        );
        assert_eq!(view.label, "Public service");
        assert_eq!(view.credential_type, "none");
        assert_eq!(view.status, "active");
        assert!(view.auto_connected);
        assert_eq!(
            view.endpoint_url, "https://example.com",
            "the internal view keeps the target for routing; response DTOs redact it"
        );
    }

    #[test]
    fn build_key_view_marks_dangling_api_key_reference() {
        let service = sample_service("bearer");
        let endpoint = sample_endpoint();
        let view = build_key_view(
            &service,
            &endpoint,
            None,
            &HashMap::new(),
            &HashMap::new(),
            crate::services::user_service_service::CredentialSource::Personal,
        );

        assert!(view.credential_missing);
        assert_eq!(view.api_key_id, None);
        assert_eq!(view.credential_type, "none");
    }

    #[test]
    fn build_key_view_does_not_mark_credentialless_service_as_dangling() {
        let mut service = sample_service("none");
        service.api_key_id = None;
        let endpoint = sample_endpoint();
        let view = build_key_view(
            &service,
            &endpoint,
            None,
            &HashMap::new(),
            &HashMap::new(),
            crate::services::user_service_service::CredentialSource::Personal,
        );

        assert!(!view.credential_missing);
        assert_eq!(view.credential_type, "none");
    }

    #[test]
    fn auto_provision_source_id_is_user_scoped() {
        assert_ne!(
            auto_provision_source_id("user-1", "svc-1"),
            auto_provision_source_id("user-2", "svc-1")
        );
    }

    #[test]
    fn identity_config_from_downstream_service_preserves_catalog_settings() {
        let service = sample_catalog_service();

        let identity = identity_config_from_downstream_service(&service);
        assert_eq!(identity.identity_propagation_mode, "both");
        assert!(identity.identity_include_user_id);
        assert!(identity.identity_include_email);
        assert_eq!(
            identity.identity_jwt_audience.as_deref(),
            Some("https://aud.example.com")
        );
        assert!(!identity.forward_access_token);
        assert!(identity.inject_delegation_token);
        assert_eq!(identity.delegation_token_scope, "proxy:* llm:status");
    }

    #[test]
    fn identity_config_defaults_include_flags_when_mode_active_but_all_flags_off() {
        let mut service = sample_catalog_service();
        service.identity_propagation_mode = "headers".to_string();
        service.identity_include_user_id = false;
        service.identity_include_email = false;
        service.identity_include_name = false;

        let identity = identity_config_from_downstream_service(&service);
        assert_eq!(identity.identity_propagation_mode, "headers");
        assert!(
            identity.identity_include_user_id,
            "should default to true when mode is active but all flags off"
        );
        assert!(
            identity.identity_include_email,
            "should default to true when mode is active but all flags off"
        );
        assert!(
            identity.identity_include_name,
            "should default to true when mode is active but all flags off"
        );
    }

    #[test]
    fn identity_config_respects_explicit_flags_when_some_are_set() {
        let mut service = sample_catalog_service();
        service.identity_propagation_mode = "headers".to_string();
        service.identity_include_user_id = false;
        service.identity_include_email = true;
        service.identity_include_name = false;

        let identity = identity_config_from_downstream_service(&service);
        assert!(
            !identity.identity_include_user_id,
            "explicit false should be preserved"
        );
        assert!(identity.identity_include_email);
        assert!(
            !identity.identity_include_name,
            "explicit false should be preserved"
        );
    }

    #[test]
    fn identity_config_no_default_for_mode_none() {
        let mut service = sample_catalog_service();
        service.identity_propagation_mode = "none".to_string();
        service.identity_include_user_id = false;
        service.identity_include_email = false;
        service.identity_include_name = false;

        let identity = identity_config_from_downstream_service(&service);
        assert!(!identity.identity_include_user_id);
        assert!(!identity.identity_include_email);
        assert!(!identity.identity_include_name);
    }

    // ─── validate_catalog_credential ──────────────────

    fn lark_bot_catalog_service() -> DownstreamService {
        let mut svc = sample_catalog_service();
        svc.slug = "api-lark-bot".to_string();
        svc.auth_method = "token_exchange".to_string();
        svc.auth_key_name = String::new();
        svc.token_exchange_config = Some(TokenExchangeConfig {
            endpoint: "{base_url}/open-apis/auth/v3/tenant_access_token/internal".to_string(),
            request_encoding: "json".to_string(),
            request_template: serde_json::json!({
                "app_id": "$app_id",
                "app_secret": "$app_secret",
            }),
            token_response_path: "tenant_access_token".to_string(),
            ttl_response_path: Some("expire".to_string()),
            default_ttl_secs: 7200,
            injection: "bearer".to_string(),
            error_code_path: Some("code".to_string()),
            error_message_path: Some("msg".to_string()),
            credential_fields: vec![
                CredentialFieldSpec {
                    name: "app_id".to_string(),
                    label: "App ID".to_string(),
                    placeholder: None,
                    secret: false,
                },
                CredentialFieldSpec {
                    name: "app_secret".to_string(),
                    label: "App Secret".to_string(),
                    placeholder: None,
                    secret: true,
                },
            ],
        });
        svc
    }

    #[test]
    fn validate_token_exchange_credential_accepts_well_formed_json() {
        let svc = lark_bot_catalog_service();
        validate_catalog_credential(&svc, r#"{"app_id":"cli_xxx","app_secret":"yyy"}"#)
            .expect("well-formed credential must be accepted");
    }

    #[test]
    fn validate_token_exchange_credential_rejects_raw_string_from_old_cli() {
        // Regression: an older CLI running `nyxid service add api-lark-bot`
        // against a new-server catalog would POST /api/v1/keys with
        // `credential: "<just the app_secret>"`. Under the new
        // token_exchange auth method that's unusable -- the proxy's
        // parse_credential needs {app_id, app_secret}. We fail at
        // registration time with a message that tells the caller how
        // to recover instead of silently creating a broken binding.
        let svc = lark_bot_catalog_service();
        let err = validate_catalog_credential(&svc, "just-the-app-secret")
            .expect_err("raw-string credential must be rejected");
        let msg = err.to_string();
        assert!(
            matches!(err, AppError::BadRequest(_)),
            "expected BadRequest, got: {msg}"
        );
        // The error must tell the user which fields are required and
        // point them at the update path.
        assert!(msg.contains("api-lark-bot"), "msg: {msg}");
        assert!(msg.contains("app_id"), "msg: {msg}");
        assert!(msg.contains("app_secret"), "msg: {msg}");
        assert!(msg.contains("nyxid update"), "msg: {msg}");
    }

    #[test]
    fn validate_token_exchange_credential_rejects_missing_field() {
        let svc = lark_bot_catalog_service();
        let err = validate_catalog_credential(&svc, r#"{"app_id":"cli_xxx"}"#)
            .expect_err("credential missing app_secret must be rejected");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[test]
    fn validate_token_exchange_credential_is_noop_for_body_auth_service() {
        // Existing users on the old body-auth path still POST just the
        // app_secret string. The helper must short-circuit for any
        // auth_method other than token_exchange so it doesn't reject
        // perfectly valid pre-#220 bindings.
        let mut svc = lark_bot_catalog_service();
        svc.auth_method = "body".to_string();
        svc.auth_key_name = "app_secret".to_string();
        validate_catalog_credential(&svc, "raw-app-secret")
            .expect("body auth credentials must pass through without validation");
    }

    #[test]
    fn validate_token_exchange_credential_errors_cleanly_if_catalog_missing_config() {
        // Data integrity guard: if the catalog row somehow has
        // auth_method=token_exchange but no token_exchange_config, we
        // surface a clear Internal error pointing at the catalog slug
        // so admins know where to look.
        let mut svc = lark_bot_catalog_service();
        svc.token_exchange_config = None;
        let err = validate_catalog_credential(&svc, r#"{"app_id":"x","app_secret":"y"}"#)
            .expect_err("missing config must fail with an Internal error");
        assert!(matches!(err, AppError::Internal(_)));
        assert!(err.to_string().contains("api-lark-bot"));
    }

    // ─── Developer app auto-provision visibility tests ─────────────────

    #[test]
    fn build_key_view_sets_source_app_name_from_map() {
        let mut service = sample_service("none");
        service.source = Some(AUTO_PROVISION_SOURCE.to_string());
        service.source_app_id = Some("app-123".to_string());
        let endpoint = sample_endpoint();

        let app_map: HashMap<String, String> = [("app-123".to_string(), "My Dev App".to_string())]
            .into_iter()
            .collect();

        let view = build_key_view(
            &service,
            &endpoint,
            None,
            &HashMap::new(),
            &app_map,
            crate::services::user_service_service::CredentialSource::Personal,
        );

        assert!(view.auto_connected);
        assert_eq!(view.source_app_id.as_deref(), Some("app-123"));
        assert_eq!(view.source_app_name.as_deref(), Some("My Dev App"));
    }

    #[test]
    fn build_key_view_no_source_app_for_public_auto_provision() {
        let mut service = sample_service("none");
        service.source = Some(AUTO_PROVISION_SOURCE.to_string());
        // No source_app_id set -- public auto-provision
        let endpoint = sample_endpoint();

        let view = build_key_view(
            &service,
            &endpoint,
            None,
            &HashMap::new(),
            &HashMap::new(),
            crate::services::user_service_service::CredentialSource::Personal,
        );

        assert!(view.auto_connected);
        assert!(view.source_app_id.is_none());
        assert!(view.source_app_name.is_none());
    }

    #[test]
    fn build_key_view_source_app_id_without_matching_name() {
        // Edge case: source_app_id exists but app was deleted (not in map)
        let mut service = sample_service("none");
        service.source = Some(AUTO_PROVISION_SOURCE.to_string());
        service.source_app_id = Some("deleted-app".to_string());
        let endpoint = sample_endpoint();

        let view = build_key_view(
            &service,
            &endpoint,
            None,
            &HashMap::new(),
            &HashMap::new(), // empty map -- app not found
            crate::services::user_service_service::CredentialSource::Personal,
        );

        assert!(view.auto_connected);
        assert_eq!(view.source_app_id.as_deref(), Some("deleted-app"));
        assert!(
            view.source_app_name.is_none(),
            "deleted app should not resolve a name"
        );
    }

    #[test]
    fn build_key_view_not_auto_connected_without_source() {
        let service = sample_service("bearer");
        let endpoint = sample_endpoint();

        let view = build_key_view(
            &service,
            &endpoint,
            None,
            &HashMap::new(),
            &HashMap::new(),
            crate::services::user_service_service::CredentialSource::Personal,
        );

        assert!(!view.auto_connected);
        assert!(view.source_app_id.is_none());
        assert!(view.source_app_name.is_none());
    }

    #[test]
    fn build_key_view_parses_granted_scopes_from_token_scopes() {
        let service = sample_service("bearer");
        let endpoint = sample_endpoint();
        let mut ak = sample_api_key("oauth2");
        ak.token_scopes =
            Some("tweet.read, tweet.write  users.read,tweet.read\ntweet.write".to_string());

        let view = build_key_view(
            &service,
            &endpoint,
            Some(&ak),
            &HashMap::new(),
            &HashMap::new(),
            crate::services::user_service_service::CredentialSource::Personal,
        );

        assert_eq!(
            view.granted_scopes,
            Some(vec![
                "tweet.read".to_string(),
                "tweet.write".to_string(),
                "users.read".to_string(),
            ])
        );
    }

    #[test]
    fn build_key_view_granted_scopes_none_when_absent_or_blank() {
        let service = sample_service("bearer");
        let endpoint = sample_endpoint();

        // No api key at all.
        let v1 = build_key_view(
            &service,
            &endpoint,
            None,
            &HashMap::new(),
            &HashMap::new(),
            crate::services::user_service_service::CredentialSource::Personal,
        );
        assert!(v1.granted_scopes.is_none());

        // Whitespace-only token_scopes collapses to None (not Some(vec![])).
        let mut ak = sample_api_key("oauth2");
        ak.token_scopes = Some("   ".to_string());
        let v2 = build_key_view(
            &service,
            &endpoint,
            Some(&ak),
            &HashMap::new(),
            &HashMap::new(),
            crate::services::user_service_service::CredentialSource::Personal,
        );
        assert!(v2.granted_scopes.is_none());
    }

    /// Visibility eligibility matrix (documents the logic, not an integration test)
    #[test]
    fn visibility_eligibility_rules() {
        use crate::models::downstream_service::test_helpers::dummy_service;

        let consented: std::collections::HashSet<String> =
            ["app-a".to_string()].into_iter().collect();

        // Public service: always eligible
        let mut public_svc = dummy_service();
        public_svc.visibility = "public".to_string();
        assert_ne!(public_svc.visibility, "private");

        // Private + developer_app_ids with matching consent: eligible
        let mut private_with_consent = dummy_service();
        private_with_consent.visibility = "private".to_string();
        private_with_consent.developer_app_ids = Some(vec!["app-a".to_string()]);
        let matched = private_with_consent
            .developer_app_ids
            .as_ref()
            .unwrap()
            .iter()
            .find(|id| consented.contains(id.as_str()));
        assert!(
            matched.is_some(),
            "private with matching consent should be eligible"
        );

        // Private + developer_app_ids without matching consent: ineligible
        let mut private_no_consent = dummy_service();
        private_no_consent.visibility = "private".to_string();
        private_no_consent.developer_app_ids = Some(vec!["app-b".to_string()]);
        let matched = private_no_consent
            .developer_app_ids
            .as_ref()
            .unwrap()
            .iter()
            .find(|id| consented.contains(id.as_str()));
        assert!(
            matched.is_none(),
            "private without matching consent should be ineligible"
        );

        // Private without developer_app_ids: ineligible
        let mut private_no_apps = dummy_service();
        private_no_apps.visibility = "private".to_string();
        private_no_apps.developer_app_ids = None;
        assert!(
            private_no_apps.developer_app_ids.is_none(),
            "private without developer_app_ids should never auto-provision"
        );

        // Private with empty developer_app_ids: ineligible
        let mut private_empty_apps = dummy_service();
        private_empty_apps.visibility = "private".to_string();
        private_empty_apps.developer_app_ids = Some(vec![]);
        let has_match = private_empty_apps
            .developer_app_ids
            .as_ref()
            .unwrap()
            .iter()
            .any(|id| consented.contains(id.as_str()));
        assert!(
            !has_match,
            "private with empty developer_app_ids should never auto-provision"
        );
    }

    // ───────────────────────────────────────────────────────────────────
    // Multi-connection OAuth: end-to-end `create_key` integration tests.
    // These prove step 19 — the silent-alias removal — actually works:
    // a second codex / Lark add produces an independent connection
    // instead of aliasing onto the first.
    // ───────────────────────────────────────────────────────────────────

    /// Minimal valid `ProviderConfig` for the multi-connection tests.
    /// `provider_type` drives the create_key branch under test
    /// (`oauth2` / `device_code` → mint a fresh connection_id;
    /// `api_key` → legacy reuse path).
    fn multi_conn_provider(provider_type: &str) -> ProviderConfig {
        ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: uuid::Uuid::new_v4().to_string(),
            slug: format!("prov-{}", uuid::Uuid::new_v4()),
            name: "Multi-Conn Test Provider".to_string(),
            description: None,
            provider_type: provider_type.to_string(),
            authorization_url: Some("https://example.com/authorize".to_string()),
            token_url: Some("https://example.com/token".to_string()),
            revocation_url: None,
            revocation: None,
            default_scopes: None,
            client_id_encrypted: None,
            client_secret_encrypted: None,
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
            requires_gateway_url: false,
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    async fn insert_modern_oauth_service(
        db: &mongodb::Database,
        user_id: &str,
        provider_id: &str,
        service_id: &str,
        oauth_client_id: Option<&str>,
    ) {
        insert_provider_backed_service(db, user_id, provider_id, service_id, "oauth2").await;
        let key_id = format!("key-{service_id}");
        let mut key = db
            .collection::<UserApiKey>(USER_API_KEYS)
            .find_one(doc! { "_id": &key_id })
            .await
            .unwrap()
            .unwrap();
        key.connection_id = Some(uuid::Uuid::new_v4().to_string());
        key.access_token_encrypted = Some(
            fixtures::key(
                &key.id,
                &key.user_id,
                "access_token_encrypted",
                b"access-token",
            )
            .await,
        );
        if let Some(client_id) = oauth_client_id {
            key.credential_source = Some("byo".to_string());
            key.user_oauth_client_id_encrypted = Some(
                fixtures::key(
                    &key.id,
                    &key.user_id,
                    "user_oauth_client_id_encrypted",
                    client_id.as_bytes(),
                )
                .await,
            );
            key.user_oauth_client_secret_encrypted = Some(
                fixtures::key(
                    &key.id,
                    &key.user_id,
                    "user_oauth_client_secret_encrypted",
                    b"client-secret",
                )
                .await,
            );
        } else {
            key.credential_source = Some("platform".to_string());
        }
        db.collection::<UserApiKey>(USER_API_KEYS)
            .replace_one(doc! { "_id": &key_id }, key)
            .await
            .unwrap();
    }

    fn grant_provider() -> ProviderConfig {
        let mut provider = multi_conn_provider("oauth2");
        provider.slug = "github".to_string();
        provider.name = "GitHub".to_string();
        provider.revocation = Some(RevocationConfig {
            effect_scope: None,
            request_encoding: "form".to_string(),
            style: "github".to_string(),
            url: "https://api.github.com/applications".to_string(),
            auth: "basic".to_string(),
            revokes_grant: true,
        });
        provider
    }

    fn test_audit_actor(user_id: &str) -> super::AuditActor {
        super::AuditActor {
            user_id: user_id.to_string(),
            ip_address: Some("127.0.0.1".to_string()),
            user_agent: Some("w3-test".to_string()),
            api_key_id: None,
            api_key_name: None,
        }
    }

    #[test]
    fn disconnect_options_reject_conflicting_or_unknown_scope() {
        assert!(
            super::DisconnectOptions {
                cascade_grant: true,
                grant_scope: Some("token".to_string()),
            }
            .validate()
            .is_err()
        );
        assert!(
            super::DisconnectOptions {
                cascade_grant: false,
                grant_scope: Some("grant".to_string()),
            }
            .validate()
            .is_err()
        );
    }

    #[tokio::test]
    async fn disabled_github_service_with_failed_credential_is_deleted_with_its_grant() {
        let Some(db) = connect_test_database("unified_revocation_disabled_github").await else {
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider = grant_provider();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        insert_modern_oauth_service(&db, &user_id, &provider.id, "disabled-github", None).await;
        db.collection::<UserService>(USER_SERVICES)
            .update_one(
                doc! { "_id": "disabled-github" },
                doc! { "$set": { "is_active": false } },
            )
            .await
            .unwrap();
        db.collection::<UserApiKey>(USER_API_KEYS)
            .update_one(
                doc! { "_id": "key-disabled-github" },
                doc! { "$set": { "status": "failed" } },
            )
            .await
            .unwrap();

        let result = super::disconnect_credentials(
            &db,
            &encryption_keys,
            &user_id,
            &test_audit_actor(&user_id),
            super::DisconnectTarget::UserService("disabled-github"),
            super::DisconnectOptions::default(),
        )
        .await
        .unwrap();

        assert_eq!(result.deleted_services.len(), 1);
        assert!(
            db.collection::<UserEndpoint>(USER_ENDPOINTS)
                .find_one(doc! { "_id": "ep-disabled-github" })
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            db.collection::<UserApiKey>(USER_API_KEYS)
                .find_one(doc! { "_id": "key-disabled-github" })
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn deleting_a_service_keeps_a_credential_another_active_service_uses() {
        let Some(db) = connect_test_database("unified_delete_shared_credential").await else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider = multi_conn_provider("api_key");
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        for service in ["shared-one", "shared-two"] {
            insert_provider_backed_service(&db, &user_id, &provider.id, service, "api_key").await;
        }
        let services = db.collection::<UserService>(USER_SERVICES);
        services
            .update_one(
                doc! { "_id": "shared-two" },
                doc! { "$set": { "api_key_id": "key-shared-one" } },
            )
            .await
            .unwrap();
        let keys = db.collection::<UserApiKey>(USER_API_KEYS);
        let endpoints = db.collection::<UserEndpoint>(USER_ENDPOINTS);

        for (service, last) in [("shared-one", false), ("shared-two", true)] {
            let result = super::disconnect_credentials(
                &db,
                &encryption_keys,
                &user_id,
                &test_audit_actor(&user_id),
                super::DisconnectTarget::UserService(service),
                super::DisconnectOptions::default(),
            )
            .await
            .unwrap();
            assert_eq!(result.deleted_services.len(), 1);
            let endpoint = endpoints
                .find_one(doc! { "_id": format!("ep-{service}") })
                .await
                .unwrap();
            assert!(endpoint.is_none());
            let row = services.find_one(doc! { "_id": service }).await.unwrap();
            assert!(!row.unwrap().is_active);
            let key = keys.find_one(doc! { "_id": "key-shared-one" });
            assert_eq!(key.await.unwrap().is_none(), last);
            let other = services.find_one(doc! { "_id": "shared-two" }).await;
            assert_eq!(other.unwrap().unwrap().is_active, !last);
        }
    }

    #[tokio::test]
    async fn grant_cascade_includes_disabled_sibling_but_not_deleted_tombstone() {
        let Some(db) = connect_test_database("unified_revocation_disabled_sibling").await else {
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider = grant_provider();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        for service_id in ["active-github", "disabled-github", "deleted-github"] {
            insert_modern_oauth_service(&db, &user_id, &provider.id, service_id, None).await;
        }
        db.collection::<UserService>(USER_SERVICES)
            .update_many(
                doc! { "_id": { "$in": ["disabled-github", "deleted-github"] } },
                doc! { "$set": { "is_active": false } },
            )
            .await
            .unwrap();
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .delete_one(doc! { "_id": "ep-deleted-github" })
            .await
            .unwrap();

        let err = super::disconnect_credentials(
            &db,
            &encryption_keys,
            &user_id,
            &test_audit_actor(&user_id),
            super::DisconnectTarget::UserService("active-github"),
            super::DisconnectOptions::default(),
        )
        .await
        .unwrap_err();
        let AppError::GrantCascadeConfirmationRequired(payload) = err else {
            panic!("expected grant cascade confirmation");
        };
        assert_eq!(payload.siblings.len(), 2);
        assert!(
            payload
                .siblings
                .iter()
                .any(|s| s.user_service_id == "disabled-github")
        );
        assert!(
            payload
                .siblings
                .iter()
                .all(|s| s.user_service_id != "deleted-github")
        );

        let result = super::disconnect_credentials(
            &db,
            &encryption_keys,
            &user_id,
            &test_audit_actor(&user_id),
            super::DisconnectTarget::UserService("active-github"),
            super::DisconnectOptions {
                cascade_grant: true,
                grant_scope: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(result.deleted_services.len(), 2);
        assert!(
            db.collection::<UserEndpoint>(USER_ENDPOINTS)
                .find_one(doc! { "_id": "ep-disabled-github" })
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn grant_sibling_conflict_leaves_all_records_untouched() {
        let Some(db) = connect_test_database("unified_revocation_sibling_guard").await else {
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider = grant_provider();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        insert_modern_oauth_service(&db, &user_id, &provider.id, "svc-primary", None).await;
        insert_modern_oauth_service(&db, &user_id, &provider.id, "svc-sibling", None).await;
        let mut orphan_key = sample_api_key("oauth2");
        orphan_key.id = "orphan-key".to_string();
        orphan_key.user_id = user_id.clone();
        orphan_key.label = "Orphan OAuth credential".to_string();
        orphan_key.provider_config_id = Some(provider.id.clone());
        orphan_key.connection_id = Some(uuid::Uuid::new_v4().to_string());
        orphan_key.credential_source = Some("platform".to_string());
        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(orphan_key)
            .await
            .unwrap();
        insert_provider_token(&db, &user_id, &provider.id).await;

        let err = super::disconnect_credentials(
            &db,
            &encryption_keys,
            &user_id,
            &test_audit_actor(&user_id),
            super::DisconnectTarget::UserService("svc-primary"),
            super::DisconnectOptions::default(),
        )
        .await
        .expect_err("grant siblings require explicit confirmation");
        let AppError::GrantCascadeConfirmationRequired(payload) = err else {
            panic!("unexpected error: {err:?}");
        };
        assert_eq!(payload.siblings.len(), 3);
        let service_sibling = payload
            .siblings
            .iter()
            .find(|sibling| sibling.name == "svc-sibling")
            .expect("service sibling");
        assert_eq!(service_sibling.user_service_id, "svc-sibling");
        assert_eq!(service_sibling.slug, "svc-sibling");
        for non_service in payload
            .siblings
            .iter()
            .filter(|sibling| sibling.name != "svc-sibling")
        {
            assert!(non_service.user_service_id.is_empty());
            assert!(non_service.slug.is_empty());
        }
        assert_eq!(
            db.collection::<UserApiKey>(USER_API_KEYS)
                .count_documents(doc! { "user_id": &user_id })
                .await
                .unwrap(),
            3
        );
        assert_eq!(
            db.collection::<UserService>(USER_SERVICES)
                .count_documents(doc! { "user_id": &user_id, "is_active": true })
                .await
                .unwrap(),
            2
        );
    }

    #[tokio::test]
    async fn token_scope_removes_only_initiating_connection() {
        let Some(db) = connect_test_database("unified_revocation_token_scope").await else {
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider = grant_provider();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        for service_id in ["svc-primary", "svc-sibling"] {
            insert_modern_oauth_service(&db, &user_id, &provider.id, service_id, None).await;
        }

        let result = super::disconnect_credentials(
            &db,
            &encryption_keys,
            &user_id,
            &test_audit_actor(&user_id),
            super::DisconnectTarget::UserService("svc-primary"),
            super::DisconnectOptions {
                cascade_grant: false,
                grant_scope: Some("token".to_string()),
            },
        )
        .await
        .unwrap();

        assert_eq!(result.deleted_services.len(), 1);
        assert!(
            db.collection::<UserApiKey>(USER_API_KEYS)
                .find_one(doc! { "_id": "key-svc-primary" })
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            db.collection::<UserApiKey>(USER_API_KEYS)
                .find_one(doc! { "_id": "key-svc-sibling" })
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            db.collection::<UserService>(USER_SERVICES)
                .find_one(doc! { "_id": "svc-sibling", "is_active": true })
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn missing_provider_cannot_bypass_expected_version_before_disconnect_claim() {
        let db = connect_test_database("disconnect_missing_provider_version")
            .await
            .expect("Mongo fixture required");
        let keys = test_encryption_keys();
        let owner = uuid::Uuid::new_v4().to_string();
        let id = insert_provider_token(&db, &owner, "removed-provider-config").await;
        let before = db
            .collection::<bson::Document>(USER_PROVIDER_TOKENS)
            .find_one(doc! {"_id":&id})
            .await
            .unwrap()
            .unwrap();
        let actor = test_audit_actor(&owner);
        let context = super::DisconnectClaim {
            audit: None,
            db: &db,
            keys: &keys,
            owner: &owner,
            provider: None,
            scope: super::oauth_revocation::RevocationScope::Token,
            actor: &actor,
            cascade_record_count: 1,
            grant_effect_id: None,
            remote_key_id: None,
        };
        assert!(matches!(
            super::claim_disconnect_source(&context, USER_PROVIDER_TOKENS, &id, Some(0)).await,
            Err(AppError::Conflict(_))
        ));
        assert_eq!(
            db.collection::<bson::Document>(USER_PROVIDER_TOKENS)
                .find_one(doc! {"_id":&id})
                .await
                .unwrap()
                .unwrap(),
            before
        );
        assert_eq!(
            db.collection::<bson::Document>(
                super::super::personal_erasure_service::provider::EFFECTS
            )
            .count_documents(doc! {})
            .await
            .unwrap(),
            0
        );
        // Legacy absent state_version still means zero, independent of config.
        db.collection::<bson::Document>(USER_PROVIDER_TOKENS)
            .update_one(doc! {"_id":&id}, doc! {"$unset":{"state_version":""}})
            .await
            .unwrap();
        assert!(
            super::claim_disconnect_source(&context, USER_PROVIDER_TOKENS, &id, Some(0))
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            db.collection::<bson::Document>(
                super::super::personal_erasure_service::provider::EFFECTS
            )
            .find_one(
                doc! {"source_id":&id,"status":"pending","capability_encrypted":{"$exists":true}}
            )
            .await
            .unwrap()
            .is_some()
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn disconnect_restart_after_atomic_source_claim_recovers_exact_remote_obligation() {
        let db = connect_test_database("disconnect_restart_atomic_claim")
            .await
            .expect("Mongo fixture required");
        crate::test_utils::init_test_audit_chain_hmac_key();
        let keys = test_encryption_keys();
        let owner = uuid::Uuid::new_v4().to_string();
        let sends = Arc::new(AtomicUsize::new(0));
        let observed = sends.clone();
        let app = Router::new().route(
            "/revoke",
            post(move || {
                observed.fetch_add(1, Ordering::SeqCst);
                async { axum::Json(serde_json::json!({ "ok": true })) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/revoke", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut provider = multi_conn_provider("oauth2");
        provider.revocation = Some(RevocationConfig {
            effect_scope: Some(crate::models::provider_config::RevocationEffectScope::TokenOnly),
            style: "self_bearer".into(),
            url,
            auth: "none".into(),
            revokes_grant: false,
            request_encoding: "form".into(),
        });
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        insert_modern_oauth_service(&db, &owner, &provider.id, "crash-source", None).await;
        let pause = Arc::new(super::DisconnectClaimPause::default());
        let stopped = pause.clone();
        let task_db = db.clone();
        let task_owner = owner.clone();
        let writer = tokio::spawn(super::DISCONNECT_CLAIM_PAUSE.scope(stopped, async move {
            super::disconnect_credentials(
                &task_db,
                &keys,
                &task_owner,
                &test_audit_actor(&task_owner),
                super::DisconnectTarget::UserService("crash-source"),
                super::DisconnectOptions::default(),
            )
            .await
        }));
        tokio::time::timeout(std::time::Duration::from_secs(10), pause.entered.notified())
            .await
            .unwrap();
        writer.abort();
        assert!(writer.await.unwrap_err().is_cancelled());
        let effects = super::super::personal_erasure_service::provider::EFFECTS;
        let effect = db
            .collection::<bson::Document>(effects)
            .find_one(doc! {"source_id":"key-crash-source"})
            .await
            .unwrap()
            .unwrap();
        assert!(effect.contains_key("capability_encrypted"));
        assert_eq!(effect.get_str("status"), Ok("pending"));
        assert!(
            db.collection::<UserApiKey>(USER_API_KEYS)
                .find_one(doc! {"_id":"key-crash-source"})
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(sends.load(Ordering::SeqCst), 0);
        // A fresh worker owns all necessary material after the caller is gone.
        let restart_keys = test_encryption_keys();
        super::super::personal_erasure_service::provider::drain_one(&db, &restart_keys)
            .await
            .unwrap();
        assert_eq!(sends.load(Ordering::SeqCst), 1);
        let done = db
            .collection::<bson::Document>(effects)
            .find_one(doc! {"_id":effect.get_str("_id").unwrap()})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(done.get_str("status"), Ok("complete"));
        assert!(!done.contains_key("capability_encrypted"));
        server.abort();
        db.drop().await.unwrap();
    }

    async fn import_copy_for_owner(
        db: &mongodb::Database,
        keys: &crate::crypto::aes::EncryptionKeys,
        owner: &str,
        provider: &str,
        token: &str,
    ) -> AppResult<UserApiKey> {
        super::super::user_api_key_service::create_api_key(
            db,
            keys,
            owner,
            super::super::user_api_key_service::CreateApiKeyParams {
                label: "manually imported retained copy",
                credential_type: "bearer",
                credential: token,
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: Some(provider),
                connection_id: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "active",
                source: None,
                source_id: None,
            },
        )
        .await
    }

    #[tokio::test]
    async fn direct_disconnect_and_cross_owner_manual_import_remain_independent() {
        for import_before_dispatch in [true, false] {
            let db = crate::test_utils::connect_transaction_test_database(
                "direct_disconnect_import_race",
            )
            .await;
            crate::test_utils::init_test_audit_chain_hmac_key();
            let keys = test_encryption_keys();
            let owner = uuid::Uuid::new_v4().to_string();
            let org = uuid::Uuid::new_v4().to_string();
            db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
                .insert_one(crate::test_utils::test_user(
                    &org,
                    crate::models::user::UserType::Org,
                ))
                .await
                .unwrap();
            let sends = Arc::new(AtomicUsize::new(0));
            let entered = Arc::new(tokio::sync::Notify::new());
            let release = Arc::new(tokio::sync::Semaphore::new(0));
            let count = sends.clone();
            let arrived = entered.clone();
            let gate = release.clone();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/revoke", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                axum::serve(
                    listener,
                    Router::new().route(
                        "/revoke",
                        post(move || {
                            let count = count.clone();
                            let arrived = arrived.clone();
                            let gate = gate.clone();
                            async move {
                                count.fetch_add(1, Ordering::SeqCst);
                                arrived.notify_one();
                                let permit = gate.acquire().await.unwrap();
                                permit.forget();
                                axum::Json(serde_json::json!({"ok":true}))
                            }
                        }),
                    ),
                )
                .await
                .unwrap();
            });
            let mut provider = multi_conn_provider("oauth2");
            provider.revocation = Some(RevocationConfig {
                effect_scope: Some(
                    crate::models::provider_config::RevocationEffectScope::TokenOnly,
                ),
                style: "self_bearer".into(),
                url,
                auth: "none".into(),
                revokes_grant: false,
                request_encoding: "form".into(),
            });
            db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
                .insert_one(&provider)
                .await
                .unwrap();
            let mut other_provider = multi_conn_provider("api_key");
            other_provider.id = uuid::Uuid::new_v4().to_string();
            other_provider.slug = "unrelated-import-provider".into();
            db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
                .insert_one(&other_provider)
                .await
                .unwrap();
            insert_modern_oauth_service(&db, &owner, &provider.id, "held-disconnect", None).await;
            let pause = Arc::new(super::DisconnectClaimPause::default());
            let task_db = db.clone();
            let task_owner = owner.clone();
            let task_pause = pause.clone();
            let disconnect = tokio::spawn(async move {
                let task_keys = test_encryption_keys();
                let actor = test_audit_actor(&task_owner);
                let operation = Box::pin(super::disconnect_credentials(
                    &task_db,
                    &task_keys,
                    &task_owner,
                    &actor,
                    super::DisconnectTarget::UserService("held-disconnect"),
                    super::DisconnectOptions::default(),
                ));
                if import_before_dispatch {
                    super::DISCONNECT_CLAIM_PAUSE
                        .scope(task_pause, operation)
                        .await
                } else {
                    operation.await
                }
            });
            let copy = if import_before_dispatch {
                tokio::time::timeout(std::time::Duration::from_secs(10), pause.entered.notified())
                    .await
                    .unwrap();
                let copy =
                    import_copy_for_owner(&db, &keys, &org, &other_provider.id, "access-token")
                        .await
                        .unwrap();
                pause.release.notify_one();
                Some(copy)
            } else {
                None
            };
            let result = tokio::time::timeout(std::time::Duration::from_secs(10), disconnect)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(result.upstream_revocation_scheduled);
            tokio::time::timeout(std::time::Duration::from_secs(10), entered.notified())
                .await
                .unwrap();
            let copy = match copy {
                Some(copy) => copy,
                None => import_copy_for_owner(&db, &keys, &org, &other_provider.id, "access-token")
                    .await
                    .unwrap(),
            };
            assert_eq!(sends.load(Ordering::SeqCst), 1);
            assert_eq!(
                db.collection::<UserApiKey>(USER_API_KEYS)
                    .find_one(doc! {"_id":&copy.id})
                    .await
                    .unwrap()
                    .unwrap()
                    .status,
                "active"
            );
            release.add_permits(1);
            for _ in 0..100 {
                let completed = db
                    .collection::<bson::Document>(
                        super::super::personal_erasure_service::provider::EFFECTS,
                    )
                    .find_one(doc! {"source_id":"key-held-disconnect","status":"complete"})
                    .await
                    .unwrap();
                if completed.is_some() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            let effect = db
                .collection::<bson::Document>(
                    super::super::personal_erasure_service::provider::EFFECTS,
                )
                .find_one(doc! {"source_id":"key-held-disconnect"})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(effect.get_str("status"), Ok("complete"));
            assert!(!effect.contains_key("capability_encrypted"));
            assert_eq!(sends.load(Ordering::SeqCst), 1);
            assert!(
                db.collection::<UserApiKey>(USER_API_KEYS)
                    .find_one(doc! {"_id":&copy.id,"status":"active"})
                    .await
                    .unwrap()
                    .is_some()
            );
            // PD-1 preserves ordinary import availability before and after
            // another owner's independent upstream revocation.
            import_copy_for_owner(
                &db,
                &keys,
                &org,
                &other_provider.id,
                "independent-live-token",
            )
            .await
            .unwrap();
            server.abort();
            db.drop().await.unwrap();
        }
    }

    #[tokio::test]
    async fn legacy_copy_revokes_shared_token_only_after_last_key_is_deleted() {
        let Some(db) = connect_test_database("unified_revocation_legacy_last_key").await else {
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let calls = Arc::new(AtomicUsize::new(0));
        let callback_calls = Arc::clone(&calls);
        let app = Router::new().route(
            "/revoke",
            post(move || {
                let calls = Arc::clone(&callback_calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Json(serde_json::json!({ "ok": true }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let mut provider = multi_conn_provider("oauth2");
        provider.revocation = Some(RevocationConfig {
            // This fixture endpoint implements the reviewed single-token contract.
            effect_scope: Some(crate::models::provider_config::RevocationEffectScope::TokenOnly),
            request_encoding: "form".to_string(),
            style: "self_bearer".to_string(),
            url: format!("http://{address}/revoke"),
            auth: "none".to_string(),
            revokes_grant: false,
        });
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        let shared_ciphertext = fixtures::historical::shared_access();
        let token_id = insert_provider_token(&db, &user_id, &provider.id).await;
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .update_one(
                doc! { "_id": &token_id },
                doc! {
                    "$set": { "access_token_encrypted": bson::Binary {
                        subtype: bson::spec::BinarySubtype::Generic,
                        bytes: shared_ciphertext.clone(),
                    } },
                    "$unset": { "refresh_token_encrypted": "" },
                },
            )
            .await
            .unwrap();
        for service_id in ["legacy-one", "legacy-two"] {
            insert_provider_backed_service(&db, &user_id, &provider.id, service_id, "oauth2").await;
            db.collection::<UserApiKey>(USER_API_KEYS)
                .update_one(
                    doc! { "_id": format!("key-{service_id}") },
                    doc! { "$set": { "access_token_encrypted": bson::Binary {
                        subtype: bson::spec::BinarySubtype::Generic,
                        bytes: shared_ciphertext.clone(),
                    } } },
                )
                .await
                .unwrap();
        }

        crate::test_utils::init_test_audit_chain_hmac_key();

        let first = super::disconnect_credentials(
            &db,
            &encryption_keys,
            &user_id,
            &test_audit_actor(&user_id),
            super::DisconnectTarget::UserService("legacy-one"),
            super::DisconnectOptions::default(),
        )
        .await
        .unwrap();
        assert!(!first.upstream_revocation_scheduled);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(
            db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
                .find_one(doc! { "_id": &token_id, "status": "active" })
                .await
                .unwrap()
                .is_some()
        );

        let last = super::disconnect_credentials(
            &db,
            &encryption_keys,
            &user_id,
            &test_audit_actor(&user_id),
            super::DisconnectTarget::UserService("legacy-two"),
            super::DisconnectOptions::default(),
        )
        .await
        .unwrap();
        assert!(last.upstream_revocation_scheduled);
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while calls.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("last legacy copy should schedule shared-token revocation");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let revoked_token = db
            .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .find_one(doc! { "_id": &token_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(revoked_token.status, "revoked");
        assert!(revoked_token.access_token_encrypted.is_none());
    }

    #[tokio::test]
    async fn facebook_token_scope_is_local_only() {
        let Some(db) = connect_test_database("unified_revocation_facebook_token_scope").await
        else {
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let mut provider = grant_provider();
        provider.slug = "facebook".to_string();
        provider.name = "Facebook".to_string();
        provider.revocation = Some(RevocationConfig {
            effect_scope: None,
            request_encoding: "form".to_string(),
            style: "facebook_deauth".to_string(),
            url: "https://graph.facebook.com/me/permissions".to_string(),
            auth: "post".to_string(),
            revokes_grant: true,
        });
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        insert_modern_oauth_service(&db, &user_id, &provider.id, "facebook-service", None).await;

        let result = super::disconnect_credentials(
            &db,
            &encryption_keys,
            &user_id,
            &test_audit_actor(&user_id),
            super::DisconnectTarget::UserService("facebook-service"),
            super::DisconnectOptions {
                cascade_grant: false,
                grant_scope: Some("token".to_string()),
            },
        )
        .await
        .unwrap();

        assert!(!result.upstream_revocation_scheduled);
        assert_eq!(result.deleted_services.len(), 1);
    }

    #[tokio::test]
    async fn grant_guard_reports_different_oauth_app_without_deleting_it() {
        let Some(db) = connect_test_database("unified_revocation_oauth_lineage").await else {
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider = grant_provider();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        for (service_id, client_id) in [
            ("svc-primary", "client-a"),
            ("svc-sibling", "client-a"),
            ("svc-other-app", "client-b"),
        ] {
            insert_modern_oauth_service(&db, &user_id, &provider.id, service_id, Some(client_id))
                .await;
        }
        let mut orphan_other_app = sample_api_key("oauth2");
        orphan_other_app.id = "orphan-other-app".to_string();
        orphan_other_app.user_id = user_id.clone();
        orphan_other_app.label = "Orphan other-app credential".to_string();
        orphan_other_app.provider_config_id = Some(provider.id.clone());
        orphan_other_app.connection_id = Some(uuid::Uuid::new_v4().to_string());
        orphan_other_app.credential_source = Some("byo".to_string());
        orphan_other_app.user_oauth_client_id_encrypted = Some(
            fixtures::key(
                &orphan_other_app.id,
                &orphan_other_app.user_id,
                "user_oauth_client_id_encrypted",
                b"client-b",
            )
            .await,
        );
        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(orphan_other_app)
            .await
            .unwrap();

        let err = super::disconnect_credentials(
            &db,
            &encryption_keys,
            &user_id,
            &test_audit_actor(&user_id),
            super::DisconnectTarget::UserService("svc-primary"),
            super::DisconnectOptions::default(),
        )
        .await
        .unwrap_err();
        let AppError::GrantCascadeConfirmationRequired(payload) = err else {
            panic!("expected grant cascade conflict");
        };
        assert_eq!(payload.siblings.len(), 1);
        assert_eq!(payload.siblings[0].user_service_id, "svc-sibling");
        assert_eq!(payload.unaffected_other_app.len(), 2);
        let other_service = payload
            .unaffected_other_app
            .iter()
            .find(|sibling| sibling.name == "svc-other-app")
            .expect("other-app service");
        assert_eq!(other_service.user_service_id, "svc-other-app");
        assert_eq!(other_service.slug, "svc-other-app");
        let orphan = payload
            .unaffected_other_app
            .iter()
            .find(|sibling| sibling.name == "Orphan other-app credential")
            .expect("other-app orphan key");
        assert!(orphan.user_service_id.is_empty());
        assert!(orphan.slug.is_empty());
    }

    #[tokio::test]
    async fn confirmed_cascade_dispatches_one_grant_then_never_revokes_successor() {
        let Some(db) = connect_test_database("unified_revocation_confirmed_cascade").await else {
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let calls = Arc::new(AtomicUsize::new(0));
        let callback_db = db.clone();
        let callback_user = user_id.clone();
        let callback_calls = Arc::clone(&calls);
        let app = Router::new().route(
            "/applications/{client_id}/grant",
            delete(move || {
                let db = callback_db.clone();
                let user_id = callback_user.clone();
                let calls = Arc::clone(&callback_calls);
                async move {
                    let keys = db
                        .collection::<UserApiKey>(USER_API_KEYS)
                        .count_documents(doc! { "user_id": &user_id })
                        .await
                        .unwrap();
                    let active_services = db
                        .collection::<UserService>(USER_SERVICES)
                        .count_documents(doc! { "user_id": &user_id, "is_active": true })
                        .await
                        .unwrap();
                    assert_eq!(keys, 0, "upstream call began before key teardown");
                    assert_eq!(
                        active_services, 0,
                        "upstream call began before service teardown"
                    );
                    calls.fetch_add(1, Ordering::SeqCst);
                    StatusCode::NO_CONTENT
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let mut provider = grant_provider();
        provider.revocation.as_mut().unwrap().url = format!("http://{address}/applications");
        provider.client_id_encrypted =
            Some(fixtures::provider(&provider.id, "client_id_encrypted", b"client-id").await);
        provider.client_secret_encrypted = Some(
            fixtures::provider(&provider.id, "client_secret_encrypted", b"client-secret").await,
        );
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        for service_id in ["svc-primary", "svc-sibling"] {
            insert_modern_oauth_service(&db, &user_id, &provider.id, service_id, None).await;
        }

        crate::test_utils::init_test_audit_chain_hmac_key();

        let result = super::disconnect_credentials(
            &db,
            &encryption_keys,
            &user_id,
            &test_audit_actor(&user_id),
            super::DisconnectTarget::UserService("svc-primary"),
            super::DisconnectOptions {
                cascade_grant: true,
                grant_scope: None,
            },
        )
        .await
        .unwrap();
        assert!(result.upstream_revocation_scheduled);
        assert_eq!(result.deleted_services.len(), 2);

        assert_eq!(
            db.collection::<UserApiKey>(USER_API_KEYS)
                .count_documents(doc! {"user_id":&user_id})
                .await
                .unwrap(),
            0
        );
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if db
                    .collection::<bson::Document>(
                        super::super::personal_erasure_service::provider::EFFECTS,
                    )
                    .count_documents(
                        doc! {"user_id":&user_id,"status":"complete","kind":"oauth_disconnect"},
                    )
                    .await
                    .unwrap()
                    == 1
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("immediate durable grant revocation");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let successor = super::user_api_key_service::create_api_key(
            &db,
            &encryption_keys,
            &user_id,
            super::user_api_key_service::CreateApiKeyParams {
                label: "Successor authorization",
                credential_type: "oauth2",
                credential: "",
                access_token: Some("successor-access"),
                refresh_token: None,
                token_scopes: Some("read"),
                expires_at: None,
                provider_config_id: Some(&provider.id),
                connection_id: Some("successor-connection"),
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "active",
                source: None,
                source_id: None,
            },
        )
        .await
        .unwrap();
        // A confirmed receipt is final. A later drain cannot revoke a newly
        // created authorization after this one immediate grant call.
        for _ in 0..3 {
            super::super::personal_erasure_service::provider::drain_one(&db, &encryption_keys)
                .await
                .unwrap();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            db.collection::<UserApiKey>(USER_API_KEYS)
                .count_documents(doc! {"user_id":&user_id})
                .await
                .unwrap(),
            1
        );
        assert!(
            db.collection::<UserApiKey>(USER_API_KEYS)
                .find_one(doc! {"_id":&successor.id,"status":"active"})
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            db.collection::<UserService>(USER_SERVICES)
                .count_documents(doc! {"user_id":&user_id,"is_active":true})
                .await
                .unwrap(),
            0
        );
        assert_eq!(db.collection::<bson::Document>(super::super::personal_erasure_service::provider::EFFECTS)
            .count_documents(doc! {"user_id":&user_id,"kind":"oauth_disconnect","status":"complete","capability_encrypted":{"$exists":false}}).await.unwrap(),1);
    }

    /// Catalog `DownstreamService` backed by `provider`, shaped so
    /// `create_key` with an empty credential mints a `pending_auth`
    /// `UserApiKey` (auth_method != "none" so it isn't `is_truly_no_auth`).
    fn multi_conn_catalog(provider: &ProviderConfig) -> DownstreamService {
        let mut svc = sample_catalog_service();
        svc.id = uuid::Uuid::new_v4().to_string();
        svc.slug = format!("cat-{}", uuid::Uuid::new_v4());
        svc.auth_method = "bearer".to_string();
        svc.auth_key_name = "Authorization".to_string();
        svc.provider_config_id = Some(provider.id.clone());
        svc
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_catalog_key(
        db: &mongodb::Database,
        encryption_keys: &crate::crypto::aes::EncryptionKeys,
        user_id: &str,
        slug: &str,
        label: &str,
    ) -> AppResult<super::CreateKeyResult> {
        create_key(
            db,
            encryption_keys,
            user_id,
            user_id,
            Some(slug),
            None,
            "",
            label,
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
    }

    #[tokio::test]
    async fn create_key_oauth_multi_add_mints_distinct_connection_ids() {
        // THE step-19 proof: adding a device-code service (codex) twice
        // produces two INDEPENDENT pending_auth keys, each with its own
        // connection_id — not a silent alias onto the first.
        let Some(db) = connect_test_database("ukey_multi_add_distinct").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let provider = multi_conn_provider("device_code");
        let catalog = multi_conn_catalog(&provider);
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let first = create_catalog_key(&db, &encryption_keys, &user_id, &catalog.slug, "codex one")
            .await
            .expect("first codex add should succeed");
        let second =
            create_catalog_key(&db, &encryption_keys, &user_id, &catalog.slug, "codex two")
                .await
                .expect("second codex add must NOT be blocked or silently aliased");

        let key_a = first.api_key.expect("first add mints a UserApiKey");
        let key_b = second.api_key.expect("second add mints a UserApiKey");

        // Both are fresh pending_auth placeholders awaiting their own
        // device-code flow — neither short-circuited to `active`.
        assert_eq!(key_a.status, "pending_auth");
        assert_eq!(key_b.status, "pending_auth");

        // Distinct rows, distinct connection_ids — the heart of the fix.
        assert_ne!(key_a.id, key_b.id, "each add must mint its own UserApiKey");
        let conn_a = key_a.connection_id.expect("first add has a connection_id");
        let conn_b = key_b.connection_id.expect("second add has a connection_id");
        assert_ne!(
            conn_a, conn_b,
            "each add must mint a DISTINCT connection_id (no silent alias)"
        );

        // Distinct UserService rows too (different slugs, auto-disambiguated).
        assert_ne!(first.service.id, second.service.id);
        assert_ne!(first.service.slug, second.service.slug);
    }

    #[tokio::test]
    async fn create_key_oauth_ignores_existing_provider_token() {
        // Even when the user already has a `user_provider_tokens` row for
        // this provider (e.g. a legacy single-connection codex), a NEW
        // device-code add must still mint a fresh pending_auth key with
        // its own connection_id — never reuse / alias the legacy token.
        let Some(db) = connect_test_database("ukey_multi_add_ignores_legacy").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let provider = multi_conn_provider("device_code");
        let catalog = multi_conn_catalog(&provider);
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        // Pre-existing legacy provider token for (user, provider).
        let now = Utc::now();
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(UserProviderToken {
                secret_context_versions: Default::default(),
                id: uuid::Uuid::new_v4().to_string(),
                user_id: user_id.clone(),
                provider_config_id: provider.id.clone(),
                connection_id: None,
                credential_user_id: None,
                token_type: "oauth2".to_string(),
                access_token_encrypted: Some(vec![1, 2, 3]),
                refresh_token_encrypted: Some(vec![4, 5, 6]),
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
            })
            .await
            .unwrap();

        let created =
            create_catalog_key(&db, &encryption_keys, &user_id, &catalog.slug, "codex new")
                .await
                .expect("add should succeed");
        let key = created.api_key.expect("add mints a UserApiKey");

        // Fresh pending_auth placeholder — NOT activated from the legacy
        // token, NOT aliased (no source_id pointing at the legacy token).
        assert_eq!(
            key.status, "pending_auth",
            "must NOT inherit `active` from the pre-existing provider token"
        );
        assert!(
            key.connection_id.is_some(),
            "must mint its own connection_id"
        );
        assert!(
            key.access_token_encrypted.is_none(),
            "must not copy the legacy token's access token"
        );
        assert!(
            key.source_id.is_none(),
            "must not be aliased to the legacy provider token via source_id"
        );
    }

    #[tokio::test]
    async fn create_key_api_key_provider_still_reuses_existing_token() {
        // Regression guard: the silent-alias removal is scoped to
        // oauth2 / device_code providers ONLY. An `api_key`-type
        // provider with an existing token must STILL reuse it — that
        // behavior is out of scope for multi-connection and unchanged.
        let Some(db) = connect_test_database("ukey_api_key_still_reuses").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let provider = multi_conn_provider("api_key");
        let catalog = multi_conn_catalog(&provider);
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let now = Utc::now();
        let token_id = uuid::Uuid::new_v4().to_string();
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(UserProviderToken {
                secret_context_versions: Default::default(),
                id: token_id.clone(),
                user_id: user_id.clone(),
                provider_config_id: provider.id.clone(),
                connection_id: None,
                credential_user_id: None,
                token_type: "api_key".to_string(),
                access_token_encrypted: None,
                refresh_token_encrypted: None,
                token_scopes: None,
                expires_at: None,
                api_key_encrypted: Some(
                    fixtures::token(
                        &token_id,
                        &user_id,
                        "api_key_encrypted",
                        b"reusable-provider-api-key",
                    )
                    .await,
                ),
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

        let created = create_catalog_key(
            &db,
            &encryption_keys,
            &user_id,
            &catalog.slug,
            "api-key svc",
        )
        .await
        .expect("add should succeed");
        let key = created.api_key.expect("add mints a UserApiKey");

        // api_key provider: legacy reuse path is preserved — the new
        // UserApiKey is sourced from the existing provider token and
        // carries no connection_id.
        assert_eq!(
            key.source_id.as_deref(),
            Some(token_id.as_str()),
            "api_key provider must still reuse the existing provider token"
        );
        assert_eq!(
            crate::services::credential_record_service::CredentialRecord::key(&key)
                .text(
                    &encryption_keys,
                    "credential_encrypted",
                    key.credential_encrypted.as_deref().unwrap()
                )
                .await
                .unwrap()
                .as_str(),
            "reusable-provider-api-key"
        );
        assert!(
            key.connection_id.is_none(),
            "api_key provider reuse path stays connection-less"
        );
    }

    #[tokio::test]
    async fn create_key_api_key_provider_uses_a_supplied_credential_over_the_existing_token() {
        // Adding another API-key account (e.g. a second GitHub PAT through a
        // hosted link) must store the key the person entered, not silently
        // reuse the provider token already on file.
        let Some(db) = connect_test_database("ukey_api_key_supplied_wins").await else {
            eprintln!("skipping unified_key_service integration test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let provider = multi_conn_provider("api_key");
        let catalog = multi_conn_catalog(&provider);
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let now = Utc::now();
        let token_id = uuid::Uuid::new_v4().to_string();
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(UserProviderToken {
                secret_context_versions: Default::default(),
                id: token_id.clone(),
                user_id: user_id.clone(),
                provider_config_id: provider.id.clone(),
                connection_id: None,
                credential_user_id: None,
                token_type: "api_key".to_string(),
                access_token_encrypted: None,
                refresh_token_encrypted: None,
                token_scopes: None,
                expires_at: None,
                api_key_encrypted: Some(
                    fixtures::token(
                        &token_id,
                        &user_id,
                        "api_key_encrypted",
                        b"reusable-provider-api-key",
                    )
                    .await,
                ),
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

        let created = create_key(
            &db,
            &encryption_keys,
            &user_id,
            &user_id,
            Some(&catalog.slug),
            None,
            "second-account-key",
            "second account",
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .expect("add should succeed");
        let key = created.api_key.expect("add mints a UserApiKey");
        assert_ne!(key.source_id.as_deref(), Some(token_id.as_str()));
        assert_eq!(
            crate::services::credential_record_service::CredentialRecord::key(&key)
                .text(
                    &encryption_keys,
                    "credential_encrypted",
                    key.credential_encrypted.as_deref().unwrap()
                )
                .await
                .unwrap()
                .as_str(),
            "second-account-key"
        );
    }

    // ──────────────────────────────────────────────────────────────────
    // BYO Custom App credentials — end-to-end POST /keys integration.
    // These prove the user-facing flow: a Lark-style
    // `credential_mode: "user"` provider with user-supplied raw creds
    // produces a multi-connection placeholder that carries its OWN
    // encrypted Custom App credentials. Without this, refresh after
    // the first 2h token expiry fails because the connection has no
    // client_id to refresh against.
    // ──────────────────────────────────────────────────────────────────

    /// Variant of `multi_conn_catalog` with `credential_mode: "user"` —
    /// the Lark / Feishu shape.
    fn byo_user_mode_provider() -> ProviderConfig {
        let mut p = multi_conn_provider("oauth2");
        p.credential_mode = "user".to_string();
        p
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_byo_catalog_key(
        db: &mongodb::Database,
        encryption_keys: &crate::crypto::aes::EncryptionKeys,
        user_id: &str,
        slug: &str,
        label: &str,
        byo: OauthClientCredentialsInput<'_>,
    ) -> AppResult<super::CreateKeyResult> {
        create_key(
            db,
            encryption_keys,
            user_id,
            user_id,
            Some(slug),
            None,
            "",
            label,
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            byo,
            false,
        )
        .await
    }

    #[tokio::test]
    async fn public_both_mode_byo_pins_id_and_copies_without_secret() {
        let db = connect_test_database("public_both_byo")
            .await
            .expect("MongoDB required");
        let enc = test_encryption_keys();
        let owner = uuid::Uuid::new_v4().to_string();
        let mut provider = multi_conn_provider("oauth2");
        provider.credential_mode = "both".into();
        provider.token_endpoint_auth_method = "none".into();
        provider.supports_pkce = true;
        provider.client_secret_encrypted = None;
        let public_error = super::resolve_oauth_client_credentials_input(
            &db,
            &enc,
            &owner,
            &OauthClientCredentialsInput::Raw {
                client_id: "public",
                client_secret: "secret",
            },
            true,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(public_error, AppError::ValidationError(ref message) if message == "Public OAuth clients cannot use a client secret")
        );
        let confidential_error = super::resolve_oauth_client_credentials_input(
            &db,
            &enc,
            &owner,
            &OauthClientCredentialsInput::Raw {
                client_id: "confidential",
                client_secret: "",
            },
            false,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(confidential_error, AppError::BadRequest(ref message) if message == "oauth_client_id and oauth_client_secret must be supplied together")
        );
        let catalog = multi_conn_catalog(&provider);
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();
        let first = create_byo_catalog_key(
            &db,
            &enc,
            &owner,
            &catalog.slug,
            "Public BYO",
            OauthClientCredentialsInput::Raw {
                client_id: "my-public-app",
                client_secret: "",
            },
        )
        .await
        .unwrap()
        .api_key
        .unwrap();
        assert_eq!(first.credential_source.as_deref(), Some("byo"));
        assert!(first.user_oauth_client_secret_encrypted.is_none());
        let copied = create_byo_catalog_key(
            &db,
            &enc,
            &owner,
            &catalog.slug,
            "Copied public BYO",
            OauthClientCredentialsInput::CopyFrom {
                source_key_id: &first.id,
            },
        )
        .await
        .unwrap()
        .api_key
        .unwrap();
        assert_ne!(first.connection_id, copied.connection_id);
        let resolved =
            crate::services::user_credentials_service::resolve_connection_oauth_credentials(
                &db,
                &enc,
                copied.connection_id.as_deref().unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resolved.client_id.as_str(), "my-public-app");
        assert!(resolved.client_secret.is_none());
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .update_one(
                doc! {"_id": &provider.id},
                doc! {"$set": {"credential_mode": "admin"}},
            )
            .await
            .unwrap();
        let admin_error = create_byo_catalog_key(
            &db,
            &enc,
            &owner,
            &catalog.slug,
            "Reject admin-only BYO",
            OauthClientCredentialsInput::Raw {
                client_id: "custom-app",
                client_secret: "secret",
            },
        )
        .await
        .err()
        .expect("Admin-only providers reject custom app credentials");
        assert!(
            matches!(admin_error, AppError::BadRequest(ref message) if message == "This provider does not accept user-provided OAuth client credentials")
        );
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .update_one(
                doc! {"_id": &provider.id},
                doc! {"$set": {"credential_mode": "both"}},
            )
            .await
            .unwrap();
        assert!(
            create_byo_catalog_key(
                &db,
                &enc,
                &owner,
                &catalog.slug,
                "Reject public secret",
                OauthClientCredentialsInput::Raw {
                    client_id: "my-public-app",
                    client_secret: "not-allowed",
                }
            )
            .await
            .is_err()
        );
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .update_one(
                doc! {"_id": &provider.id},
                doc! {"$set": {"token_endpoint_auth_method": "client_secret_basic"}},
            )
            .await
            .unwrap();
        assert!(
            create_byo_catalog_key(
                &db,
                &enc,
                &owner,
                &catalog.slug,
                "Reject confidential without secret",
                OauthClientCredentialsInput::Raw {
                    client_id: "confidential",
                    client_secret: "",
                }
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn create_key_byo_lark_persists_credentials_on_new_key() {
        let Some(db) = connect_test_database("ukey_byo_lark_persists").await else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let provider = byo_user_mode_provider();
        let catalog = multi_conn_catalog(&provider);
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let result = create_byo_catalog_key(
            &db,
            &encryption_keys,
            &user_id,
            &catalog.slug,
            "marketing-lark",
            OauthClientCredentialsInput::Raw {
                client_id: "cli_marketing",
                client_secret: "super-secret",
            },
        )
        .await
        .expect("BYO add should succeed");

        let key = result.api_key.expect("placeholder mints a UserApiKey");
        assert_eq!(key.status, "pending_auth");
        assert!(
            key.connection_id.is_some(),
            "new add must mint connection_id"
        );
        let stored_id = key
            .user_oauth_client_id_encrypted
            .as_ref()
            .expect("BYO client_id must be encrypted on the key");
        let stored_sec = key
            .user_oauth_client_secret_encrypted
            .as_ref()
            .expect("BYO client_secret must be encrypted on the key");
        let plain_id = crate::services::credential_record_service::CredentialRecord::key(&key)
            .decrypt(
                &encryption_keys,
                "user_oauth_client_id_encrypted",
                stored_id,
            )
            .await
            .unwrap()
            .to_vec();
        let plain_sec = crate::services::credential_record_service::CredentialRecord::key(&key)
            .decrypt(
                &encryption_keys,
                "user_oauth_client_secret_encrypted",
                stored_sec,
            )
            .await
            .unwrap()
            .to_vec();
        assert_eq!(String::from_utf8(plain_id).unwrap(), "cli_marketing");
        assert_eq!(String::from_utf8(plain_sec).unwrap(), "super-secret");
    }

    #[tokio::test]
    async fn create_key_byo_lark_rejects_when_creds_missing() {
        // `credential_mode: "user"` provider with no BYO supplied must
        // surface a clear error rather than mint an unusable placeholder.
        let Some(db) = connect_test_database("ukey_byo_lark_required").await else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider = byo_user_mode_provider();
        let catalog = multi_conn_catalog(&provider);
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let err = create_byo_catalog_key(
            &db,
            &encryption_keys,
            &user_id,
            &catalog.slug,
            "no-byo-lark",
            OauthClientCredentialsInput::None,
        )
        .await
        .err()
        .expect("BYO-required provider should reject add without creds");
        assert!(matches!(err, AppError::BadRequest(ref m) if m.contains("requires user-provided")));
    }

    #[tokio::test]
    async fn create_key_byo_rejected_for_admin_mode_provider() {
        // `credential_mode: "admin"` provider should reject BYO input
        // with a clear message — same wording as the existing
        // `PUT /providers/{id}/credentials` gate.
        let Some(db) = connect_test_database("ukey_byo_admin_rejected").await else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider = multi_conn_provider("oauth2");
        assert_eq!(provider.credential_mode, "admin");
        let catalog = multi_conn_catalog(&provider);
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let err = create_byo_catalog_key(
            &db,
            &encryption_keys,
            &user_id,
            &catalog.slug,
            "admin-mode-with-byo",
            OauthClientCredentialsInput::Raw {
                client_id: "cli_x",
                client_secret: "sec_x",
            },
        )
        .await
        .err()
        .expect("admin-mode provider should reject BYO");
        assert!(
            matches!(err, AppError::BadRequest(ref m) if m.contains("does not accept user-provided"))
        );
    }

    #[tokio::test]
    async fn create_key_copy_oauth_client_from_copies_source_credentials() {
        // The link-to-existing path: create connection A with BYO creds,
        // then create connection B with `copy_oauth_client_from = A.id`.
        // B must end up with its own encrypted copy of A's plaintext
        // creds — proving the server-side decrypt-then-re-encrypt
        // (so the client never sees the source secret).
        let Some(db) = connect_test_database("ukey_byo_copy_from").await else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider = byo_user_mode_provider();
        let catalog = multi_conn_catalog(&provider);
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        // Connection A — raw creds.
        let result_a = create_byo_catalog_key(
            &db,
            &encryption_keys,
            &user_id,
            &catalog.slug,
            "marketing-lark",
            OauthClientCredentialsInput::Raw {
                client_id: "cli_marketing",
                client_secret: "super-secret",
            },
        )
        .await
        .expect("first BYO add should succeed");
        let key_a = result_a.api_key.expect("placeholder");

        // Connection B — copy_oauth_client_from = key_a.id.
        let result_b = create_byo_catalog_key(
            &db,
            &encryption_keys,
            &user_id,
            &catalog.slug,
            "support-lark",
            OauthClientCredentialsInput::CopyFrom {
                source_key_id: &key_a.id,
            },
        )
        .await
        .expect("copy-from add should succeed");
        let key_b = result_b.api_key.expect("placeholder");

        // Distinct connection_ids — these are independent connections,
        // not aliases.
        assert_ne!(
            key_a.connection_id, key_b.connection_id,
            "copy-from must mint a fresh connection_id"
        );

        let stored_id = key_b
            .user_oauth_client_id_encrypted
            .as_ref()
            .expect("copy must encrypt client_id onto B");
        let plain_id = crate::services::credential_record_service::CredentialRecord::key(&key_b)
            .decrypt(
                &encryption_keys,
                "user_oauth_client_id_encrypted",
                stored_id,
            )
            .await
            .unwrap()
            .to_vec();
        assert_eq!(String::from_utf8(plain_id).unwrap(), "cli_marketing");

        // Independence proof: the two ciphertexts must NOT be byte-equal
        // (AES-GCM has a fresh nonce per encrypt). Even though the
        // plaintext is the same Custom App, the rows are independent
        // — deleting / rotating one cannot mechanically clobber the
        // other (§5.1 of the design doc).
        let enc_a = key_a
            .user_oauth_client_id_encrypted
            .expect("A has encrypted client_id");
        let enc_b = key_b
            .user_oauth_client_id_encrypted
            .expect("B has encrypted client_id");
        assert_ne!(
            enc_a, enc_b,
            "encrypted ciphertexts must differ (fresh nonce per encrypt)"
        );
    }

    #[tokio::test]
    async fn create_key_copy_oauth_client_from_rejects_foreign_owner() {
        let Some(db) = connect_test_database("ukey_byo_copy_foreign").await else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let alice = uuid::Uuid::new_v4().to_string();
        let bob = uuid::Uuid::new_v4().to_string();
        let provider = byo_user_mode_provider();
        let catalog = multi_conn_catalog(&provider);
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        // Alice creates a BYO connection.
        let alice_result = create_byo_catalog_key(
            &db,
            &encryption_keys,
            &alice,
            &catalog.slug,
            "alice-lark",
            OauthClientCredentialsInput::Raw {
                client_id: "cli_alice",
                client_secret: "alice-secret",
            },
        )
        .await
        .unwrap();
        let alice_key_id = alice_result.api_key.unwrap().id;

        // Bob attempts to copy from Alice's key. Must be rejected with
        // NotFound so existence isn't leaked through the error type.
        let err = create_byo_catalog_key(
            &db,
            &encryption_keys,
            &bob,
            &catalog.slug,
            "bob-tries-alice",
            OauthClientCredentialsInput::CopyFrom {
                source_key_id: &alice_key_id,
            },
        )
        .await
        .err()
        .expect("foreign-owner copy should be rejected");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn create_key_copy_oauth_client_from_rejects_credentialless_source() {
        // The source key exists and is owned by the same user, but has
        // no BYO creds (e.g. legacy connection-less key). Copy must
        // be rejected with a clear message.
        let Some(db) = connect_test_database("ukey_byo_copy_no_source_creds").await else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };
        let encryption_keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider = byo_user_mode_provider();
        let catalog = multi_conn_catalog(&provider);
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        // Insert a legacy-style key (no BYO encrypted blob).
        let stripped_key_id = uuid::Uuid::new_v4().to_string();
        let now = Utc::now();
        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(UserApiKey {
                secret_context_versions: Default::default(),
                oauth_app_observation: None,
                credential_source: None,
                id: stripped_key_id.clone(),
                user_id: user_id.clone(),
                label: "Legacy".to_string(),
                credential_type: "oauth2".to_string(),
                credential_encrypted: None,
                access_token_encrypted: None,
                refresh_token_encrypted: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: Some(provider.id.clone()),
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
                created_at: now,
                updated_at: now,
                credential_epoch: 1,
            })
            .await
            .unwrap();

        let err = create_byo_catalog_key(
            &db,
            &encryption_keys,
            &user_id,
            &catalog.slug,
            "copy-from-empty",
            OauthClientCredentialsInput::CopyFrom {
                source_key_id: &stripped_key_id,
            },
        )
        .await
        .err()
        .expect("credential-less source should be rejected");
        assert!(matches!(
            err,
            AppError::BadRequest(ref m)
                if m.contains("does not carry user-provided OAuth client credentials")
        ));
    }

    #[test]
    fn generate_slug_from_label_strips_special_chars() {
        assert_eq!(generate_slug_from_label("Hello, World!"), "hello-world");
    }

    #[test]
    fn generate_slug_from_label_collapses_consecutive_hyphens() {
        assert_eq!(generate_slug_from_label("a---b---c"), "a-b-c");
    }

    #[test]
    fn generate_slug_from_label_handles_all_hyphens_as_empty() {
        assert_eq!(generate_slug_from_label("---"), "service");
    }

    #[test]
    fn resolve_openapi_spec_url_inherit_no_catalog_returns_none() {
        assert_eq!(
            resolve_openapi_spec_url(&OpenApiSpecUrlInput::Inherit, false, None),
            None
        );
    }

    #[test]
    fn resolve_openapi_spec_url_clear_always_none() {
        assert_eq!(
            resolve_openapi_spec_url(
                &OpenApiSpecUrlInput::Clear,
                false,
                Some("https://example.com/spec.json"),
            ),
            None
        );
    }

    #[test]
    fn resolve_openapi_spec_url_set_returns_trimmed_url() {
        let out = resolve_openapi_spec_url(
            &OpenApiSpecUrlInput::Set("  https://api.example.com/openapi.yaml  "),
            false,
            None,
        );
        assert_eq!(out.as_deref(), Some("https://api.example.com/openapi.yaml"));
    }

    #[test]
    fn derive_effective_auth_spr_injection_key_none_defaults_to_authorization() {
        let mut svc = sample_catalog_service();
        svc.auth_method = "none".to_string();
        svc.auth_key_name = "".to_string();
        let spr = sample_spr("bearer", None);
        let (method, key) = derive_effective_auth(&svc, Some(&spr));
        assert_eq!(method, "bearer");
        assert_eq!(key, "Authorization");
    }

    #[test]
    fn direct_credential_type_from_auth_method_handles_all_cases() {
        assert_eq!(
            direct_credential_type_from_auth_method("body"),
            Some("api_key")
        );
        assert_eq!(
            direct_credential_type_from_auth_method("path"),
            Some("api_key")
        );
        assert_eq!(
            direct_credential_type_from_auth_method("bot_bearer"),
            Some("api_key")
        );
        assert_eq!(
            direct_credential_type_from_auth_method("token_exchange"),
            Some("api_key")
        );
    }

    #[test]
    fn direct_credential_type_for_service_ssh_returns_none() {
        let key = sample_api_key("ssh_certificate");
        let service = sample_service("none");
        assert_eq!(
            direct_credential_type_for_service(&key, &service, None),
            None
        );
    }

    #[test]
    fn direct_credential_type_for_service_with_provider_uses_provider_type() {
        let key = sample_api_key("api_key");
        let service = sample_service("bearer");
        let now = Utc::now();
        let provider = ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: "p1".to_string(),
            slug: "test".to_string(),
            name: "Test".to_string(),
            description: None,
            provider_type: "device_code".to_string(),
            authorization_url: None,
            token_url: None,
            revocation_url: None,
            revocation: None,
            default_scopes: None,
            client_id_encrypted: None,
            client_secret_encrypted: None,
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
            client_id_param_name: None,
            authorization_nonce_required: false,
            requires_gateway_url: false,
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        };
        assert_eq!(
            direct_credential_type_for_service(&key, &service, Some(&provider)),
            Some("oauth2")
        );
    }

    #[tokio::test]
    async fn create_key_custom_http_no_auth_skips_api_key_creation() {
        let Some(db) = connect_test_database("unified_ext_noauth").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let result = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "",
            "No Auth Service",
            Some("no-auth-svc"),
            Some("none"),
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();
        assert!(result.api_key.is_none());
        assert_eq!(result.service.auth_method, "none");
    }

    #[tokio::test]
    async fn create_key_custom_http_requires_endpoint_url_without_node() {
        let Some(db) = connect_test_database("unified_ext_no_url").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let err = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            None,
            "secret",
            "Missing URL",
            None,
            Some("bearer"),
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .err()
        .expect("should require endpoint_url");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn create_key_custom_http_requires_credential_for_direct() {
        let Some(db) = connect_test_database("unified_ext_no_cred").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let err = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "",
            "No Cred",
            None,
            Some("bearer"),
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .err()
        .expect("should require credential");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn create_key_ssh_requires_node() {
        let Some(db) = connect_test_database("unified_ext_ssh_no_node").await else {
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let err = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            None,
            "",
            "SSH Service",
            None,
            None,
            None,
            None,
            Some(SshCreateParams {
                host: "10.0.0.1",
                port: 22,
                certificate_auth: false,
                ssh_auth_mode: SshAuthMode::ProxyOnly,
                principals: vec![],
                certificate_ttl_minutes: 30,
            }),
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .err()
        .expect("SSH should require node");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn revoke_key_returns_not_found_for_missing_service() {
        let Some(db) = connect_test_database("unified_ext_revoke_nf").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let err = revoke_key(&db, &user_id, &user_id, "nonexistent-svc")
            .await
            .expect_err("should not find");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[test]
    fn identity_config_from_downstream_mode_none_disables_all() {
        let mut svc = sample_catalog_service();
        svc.identity_propagation_mode = "none".to_string();
        svc.identity_include_user_id = false;
        svc.identity_include_email = false;
        svc.identity_include_name = false;
        let cfg = identity_config_from_downstream_service(&svc);
        assert!(!cfg.identity_include_user_id);
        assert!(!cfg.identity_include_email);
        assert!(!cfg.identity_include_name);
    }

    #[test]
    fn auto_provision_source_id_deterministic() {
        let a = auto_provision_source_id("user-1", "cat-1");
        let b = auto_provision_source_id("user-1", "cat-1");
        assert_eq!(a, b);
        let c = auto_provision_source_id("user-2", "cat-1");
        assert_ne!(a, c);
    }

    // ── slug_candidate_with_suffix tests ────────────────────────────

    #[test]
    fn slug_candidate_with_suffix_basic() {
        let result = slug_candidate_with_suffix("my-service", "2");
        assert_eq!(result, "my-service-2");
    }

    #[test]
    fn slug_candidate_with_suffix_truncates_base_to_fit() {
        let long_base = "a".repeat(MAX_SERVICE_SLUG_LEN);
        let result = slug_candidate_with_suffix(&long_base, "xyz");
        // suffix "xyz" = 3 chars, separator "-" = 1, so base can be at most 76 chars
        assert!(result.len() <= MAX_SERVICE_SLUG_LEN);
        assert!(result.ends_with("-xyz"));
        let base_part = result.strip_suffix("-xyz").unwrap();
        assert_eq!(base_part.len(), MAX_SERVICE_SLUG_LEN - 4);
    }

    #[test]
    fn slug_candidate_with_suffix_trims_trailing_hyphens_on_base() {
        let result = slug_candidate_with_suffix("my-service---", "3");
        assert_eq!(result, "my-service-3");
    }

    #[test]
    fn slug_candidate_with_suffix_empty_base_falls_back_to_service() {
        let result = slug_candidate_with_suffix("", "4");
        assert_eq!(result, "service-4");
    }

    #[test]
    fn slug_candidate_with_suffix_only_hyphens_falls_back() {
        let result = slug_candidate_with_suffix("---", "5");
        assert_eq!(result, "service-5");
    }

    #[test]
    fn slug_candidate_with_suffix_random_4_char_suffix() {
        let suffix = random_slug_suffix();
        let result = slug_candidate_with_suffix("test", &suffix);
        assert!(result.starts_with("test-"));
        assert_eq!(result.len(), 5 + RANDOM_SLUG_SUFFIX_LEN);
    }

    // ── random_slug_suffix tests ────────────────────────────────────

    #[test]
    fn random_slug_suffix_has_correct_length() {
        let suffix = random_slug_suffix();
        assert_eq!(suffix.len(), RANDOM_SLUG_SUFFIX_LEN);
    }

    #[test]
    fn random_slug_suffix_contains_only_alphanumeric() {
        for _ in 0..20 {
            let suffix = random_slug_suffix();
            assert!(
                suffix
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()),
                "suffix '{suffix}' contains non-alphanumeric chars"
            );
        }
    }

    #[test]
    fn random_slug_suffix_is_not_always_the_same() {
        let a = random_slug_suffix();
        let b = random_slug_suffix();
        let c = random_slug_suffix();
        // With 36^4 = 1.6M possibilities, three consecutive identical results
        // would require a catastrophically broken RNG.
        assert!(
            !(a == b && b == c),
            "three identical random suffixes is extremely unlikely"
        );
    }

    // ── exact_slug_conflict tests ───────────────────────────────────

    #[test]
    fn exact_slug_conflict_produces_conflict_error_with_slug_name() {
        let err = exact_slug_conflict("my-service");
        match err {
            AppError::Conflict(msg) => {
                assert!(msg.contains("my-service"));
                assert!(msg.contains("already in use"));
            }
            other => panic!("expected Conflict, got {other:?}"),
        }
    }

    // ── auto_provision_source_id format tests ───────────────────────

    #[test]
    fn auto_provision_source_id_format() {
        let id = auto_provision_source_id("user-abc", "svc-xyz");
        assert_eq!(id, "user-abc:svc-xyz");
    }

    // ── is_duplicate_key_error / is_duplicate_slug_app_error ────────

    #[test]
    fn is_duplicate_slug_app_error_false_for_non_db_errors() {
        assert!(!is_duplicate_slug_app_error(&AppError::NotFound(
            "x".into()
        )));
        assert!(!is_duplicate_slug_app_error(&AppError::BadRequest(
            "x".into()
        )));
        assert!(!is_duplicate_slug_app_error(&AppError::Internal(
            "x".into()
        )));
    }

    #[test]
    fn duplicate_key_classifier_distinguishes_reserved_id_from_slug() {
        fn duplicate_error(message: &str) -> AppError {
            let write_error: mongodb::error::WriteError = bson::from_document(doc! {
                "code": 11000,
                "codeName": "DuplicateKey",
                "errmsg": message,
            })
            .expect("deserialize duplicate-key fixture");
            AppError::DatabaseError(mongodb::error::Error::from(
                mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(
                    write_error,
                )),
            ))
        }

        let reserved_id = duplicate_error(
            "E11000 duplicate key error collection: db.user_services index: _id_ dup key: { _id: \"reserved\" }",
        );
        assert!(is_duplicate_reserved_service_id_app_error(&reserved_id));
        assert!(!is_duplicate_slug_app_error(&reserved_id));

        let slug = duplicate_error(
            "E11000 duplicate key error collection: db.user_services index: user_id_1_slug_1 dup key: { user_id: \"user\", slug: \"service\" }",
        );
        assert!(!is_duplicate_reserved_service_id_app_error(&slug));
        assert!(is_duplicate_slug_app_error(&slug));
    }

    // ── generate_slug_from_label additional edge cases ──────────────

    #[test]
    fn generate_slug_from_label_leading_special_chars() {
        assert_eq!(generate_slug_from_label("!!!hello"), "hello");
    }

    #[test]
    fn generate_slug_from_label_trailing_hyphens_trimmed() {
        // If the truncation boundary lands on a hyphen, it should be trimmed
        let label = format!("{}-", "a".repeat(MAX_SERVICE_SLUG_LEN - 1));
        let slug = generate_slug_from_label(&label);
        assert!(!slug.ends_with('-'));
    }

    #[test]
    fn generate_slug_from_label_mixed_unicode_and_ascii() {
        // Unicode chars become hyphens, then collapsed
        assert_eq!(
            generate_slug_from_label("cafe-latte-2024"),
            "cafe-latte-2024"
        );
    }

    #[test]
    fn generate_slug_from_label_numbers_only() {
        assert_eq!(generate_slug_from_label("12345"), "12345");
    }

    #[test]
    fn generate_slug_from_label_single_char() {
        assert_eq!(generate_slug_from_label("a"), "a");
    }

    // ── identity_config_from_downstream_service additional cases ────

    #[test]
    fn identity_config_from_downstream_jwt_mode_defaults_all_flags() {
        let mut svc = sample_catalog_service();
        svc.identity_propagation_mode = "jwt".to_string();
        svc.identity_include_user_id = false;
        svc.identity_include_email = false;
        svc.identity_include_name = false;

        let cfg = identity_config_from_downstream_service(&svc);
        assert_eq!(cfg.identity_propagation_mode, "jwt");
        assert!(cfg.identity_include_user_id);
        assert!(cfg.identity_include_email);
        assert!(cfg.identity_include_name);
    }

    #[test]
    fn identity_config_from_downstream_both_mode_with_partial_flags() {
        let mut svc = sample_catalog_service();
        svc.identity_propagation_mode = "both".to_string();
        svc.identity_include_user_id = true;
        svc.identity_include_email = false;
        svc.identity_include_name = false;

        let cfg = identity_config_from_downstream_service(&svc);
        // At least one flag is set, so defaults should NOT be applied
        assert!(cfg.identity_include_user_id);
        assert!(!cfg.identity_include_email);
        assert!(!cfg.identity_include_name);
    }

    #[test]
    fn identity_config_forward_access_token_propagated() {
        let mut svc = sample_catalog_service();
        svc.forward_access_token = true;
        let cfg = identity_config_from_downstream_service(&svc);
        assert!(cfg.forward_access_token);
    }

    // ── create_key: catalog path with direct credential ─────────────

    #[tokio::test]
    async fn create_key_catalog_with_credential_provisions_all_three_records() {
        let Some(db) = connect_test_database("uks_cat_cred").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("cat-cred-{}", uuid::Uuid::new_v4());

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let result = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            Some(&catalog.slug),
            None,
            "sk-test-credential",
            "My API",
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        // All three records created
        assert!(!result.endpoint.id.is_empty());
        let api_key = result.api_key.as_ref().expect("credential creates api_key");
        assert_eq!(api_key.status, "active");
        assert!(!result.service.id.is_empty());
        assert_eq!(
            result.service.catalog_service_id.as_deref(),
            Some(catalog.id.as_str())
        );
        // Identity config inherited from catalog
        assert_eq!(result.service.identity_propagation_mode, "both");
        assert!(result.service.identity_include_user_id);
        assert!(result.service.identity_include_email);
    }

    #[tokio::test]
    async fn create_key_catalog_with_endpoint_url_override() {
        let Some(db) = connect_test_database("uks_cat_ep_override").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("cat-ep-{}", uuid::Uuid::new_v4());
        catalog.base_url = "https://default.example.com".to_string();

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let result = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            Some(&catalog.slug),
            Some("https://127.0.0.2/v2"),
            "secret",
            "Override EP",
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        assert_eq!(result.endpoint.url, "https://127.0.0.2/v2");
    }

    #[tokio::test]
    async fn create_key_catalog_not_found_returns_error() {
        let Some(db) = connect_test_database("uks_cat_not_found").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let err = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            Some("nonexistent-catalog-slug"),
            None,
            "secret",
            "Missing",
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .err()
        .expect("nonexistent catalog should fail");

        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn create_key_catalog_ssh_without_node_fails() {
        let Some(db) = connect_test_database("uks_cat_ssh_no_node").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("cat-ssh-{}", uuid::Uuid::new_v4());
        catalog.service_type = "ssh".to_string();

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let err = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            Some(&catalog.slug),
            None,
            "",
            "SSH Catalog",
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .err()
        .expect("SSH catalog without node should fail");

        assert!(
            matches!(err, AppError::BadRequest(ref m) if m.contains("SSH services must be routed"))
        );
    }

    #[tokio::test]
    async fn create_key_catalog_direct_requires_credential() {
        let Some(db) = connect_test_database("uks_cat_no_cred").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("cat-nocred-{}", uuid::Uuid::new_v4());
        // Not a provider-backed service, not no-auth
        catalog.auth_method = "bearer".to_string();
        catalog.provider_config_id = None;

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let err = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            Some(&catalog.slug),
            None,
            "",
            "Direct No Cred",
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .err()
        .expect("direct catalog without credential should fail");

        assert!(matches!(err, AppError::BadRequest(ref m) if m.contains("Credential is required")));
    }

    // ── create_key: node-routed catalog ─────────────────────────────

    #[tokio::test]
    async fn create_key_catalog_node_routed_creates_node_managed_credential() {
        let Some(db) = connect_test_database("uks_cat_node").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let node_id = uuid::Uuid::new_v4().to_string();
        insert_active_node(&db, &user_id, &node_id).await;

        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("cat-node-{}", uuid::Uuid::new_v4());

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let result = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            Some(&catalog.slug),
            None,
            "",
            "Node Routed",
            None,
            None,
            None,
            Some(&node_id),
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        let api_key = result
            .api_key
            .expect("node-routed creates node_managed api_key");
        assert_eq!(api_key.credential_type, "node_managed");
        assert_eq!(api_key.status, "active");
        assert_eq!(result.service.node_id.as_deref(), Some(node_id.as_str()));
    }

    #[tokio::test]
    async fn create_key_catalog_node_routed_rejects_credential_with_provider() {
        let Some(db) = connect_test_database("uks_cat_node_prov_cred").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let node_id = uuid::Uuid::new_v4().to_string();
        insert_active_node(&db, &user_id, &node_id).await;

        let provider = multi_conn_provider("api_key");
        let mut catalog = multi_conn_catalog(&provider);
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("cat-np-{}", uuid::Uuid::new_v4());

        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let err = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            Some(&catalog.slug),
            None,
            "some-secret",
            "Node Provider",
            None,
            None,
            None,
            Some(&node_id),
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .err()
        .expect("node-routed provider with credential should fail");

        assert!(
            matches!(err, AppError::BadRequest(ref m) if m.contains("authorized on the node agent"))
        );
    }

    // ── create_key: custom HTTP with node routing ───────────────────

    #[tokio::test]
    async fn create_key_custom_http_node_routed() {
        let Some(db) = connect_test_database("uks_custom_node").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let node_id = uuid::Uuid::new_v4().to_string();
        insert_active_node(&db, &user_id, &node_id).await;

        let result = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://local-only.example.com"),
            "",
            "Node Custom",
            Some("node-custom"),
            Some("bearer"),
            Some("Authorization"),
            Some(&node_id),
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        let api_key = result.api_key.expect("node-routed custom creates api_key");
        assert_eq!(api_key.credential_type, "node_managed");
        assert_eq!(result.service.auth_method, "bearer");
        assert_eq!(result.service.node_id.as_deref(), Some(node_id.as_str()));
    }

    // ── create_key: custom HTTP with openapi_spec_url ───────────────

    #[tokio::test]
    async fn create_key_custom_http_with_openapi_spec_url() {
        let Some(db) = connect_test_database("uks_custom_spec_url").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let result = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "secret",
            "With Spec",
            Some("with-spec"),
            Some("bearer"),
            Some("Authorization"),
            None,
            None,
            None,
            OpenApiSpecUrlInput::Set("https://api.example.com/openapi.json"),
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        assert_eq!(
            result.endpoint.openapi_spec_url.as_deref(),
            Some("https://api.example.com/openapi.json")
        );
    }

    // ── create_key: custom HTTP with identity config ────────────────

    #[tokio::test]
    async fn create_key_custom_http_with_identity_config() {
        let Some(db) = connect_test_database("uks_custom_identity").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let identity = crate::services::user_service_service::IdentityConfig {
            identity_propagation_mode: "headers".to_string(),
            identity_include_user_id: true,
            identity_include_email: true,
            identity_include_name: false,
            identity_jwt_audience: Some("https://my-api.example.com".to_string()),
            forward_access_token: true,
            inject_delegation_token: false,
            delegation_token_scope: "proxy:*".to_string(),
        };

        let result = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "secret",
            "Identity Svc",
            Some("identity-svc"),
            Some("bearer"),
            Some("Authorization"),
            None,
            None,
            Some(identity),
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        assert_eq!(result.service.identity_propagation_mode, "headers");
        assert!(result.service.identity_include_user_id);
        assert!(result.service.identity_include_email);
        assert!(!result.service.identity_include_name);
        assert!(result.service.forward_access_token);
        assert_eq!(result.service.delegation_token_scope, "proxy:*");
    }

    // ── list_keys / get_key integration ─────────────────────────────

    #[tokio::test]
    async fn list_keys_returns_created_keys() {
        let Some(db) = connect_test_database("uks_list_keys").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        // Create two custom keys
        let _first = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "secret-a",
            "Service A",
            Some("svc-a"),
            Some("bearer"),
            Some("Authorization"),
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        let _second = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.2"),
            "secret-b",
            "Service B",
            Some("svc-b"),
            Some("bearer"),
            Some("Authorization"),
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        let keys = list_keys(
            &db,
            &enc,
            &user_id,
            &crate::services::platform_key_service::load_providers(&db)
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(keys.len(), 2);
        let slugs: Vec<&str> = keys.iter().map(|k| k.slug.as_str()).collect();
        assert!(slugs.contains(&"svc-a"));
        assert!(slugs.contains(&"svc-b"));

        // Verify fields on one of them
        let svc_a = keys.iter().find(|k| k.slug == "svc-a").unwrap();
        assert_eq!(svc_a.label, "Service A");
        assert_eq!(svc_a.endpoint_url, "https://127.0.0.1");
        assert_eq!(svc_a.auth_method, "bearer");
        assert_eq!(svc_a.status, "active");
        assert!(svc_a.is_active);
    }

    #[tokio::test]
    async fn list_keys_empty_for_new_user() {
        let Some(db) = connect_test_database("uks_list_empty").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let keys = list_keys(
            &db,
            &enc,
            &user_id,
            &crate::services::platform_key_service::load_providers(&db)
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        assert!(keys.is_empty());
    }

    #[tokio::test]
    async fn get_key_returns_correct_view() {
        let Some(db) = connect_test_database("uks_get_key").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let created = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "my-secret",
            "Get Test",
            Some("get-test"),
            Some("bearer"),
            Some("Authorization"),
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        let view = get_key(&db, &enc, &user_id, &created.service.id)
            .await
            .unwrap();

        assert_eq!(view.id, created.service.id);
        assert_eq!(view.slug, "get-test");
        assert_eq!(view.label, "Get Test");
        assert_eq!(view.endpoint_url, "https://127.0.0.1");
        assert_eq!(view.auth_method, "bearer");
        assert_eq!(view.credential_type, "api_key");
        assert_eq!(view.status, "active");
        assert!(view.api_key_id.is_some());
        assert!(view.is_active);
    }

    #[tokio::test]
    async fn get_key_not_found_for_wrong_user() {
        let Some(db) = connect_test_database("uks_get_key_nf").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_a = uuid::Uuid::new_v4().to_string();
        let user_b = uuid::Uuid::new_v4().to_string();

        let created = create_key(
            &db,
            &enc,
            &user_a,
            &user_a,
            None,
            Some("https://127.0.0.1"),
            "secret",
            "User A Svc",
            Some("user-a-svc"),
            Some("bearer"),
            Some("Authorization"),
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        let err = get_key(&db, &enc, &user_b, &created.service.id)
            .await
            .expect_err("wrong user should not find key");

        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn get_key_with_catalog_service_shows_catalog_name() {
        let Some(db) = connect_test_database("uks_get_key_cat").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("cat-view-{}", uuid::Uuid::new_v4());
        catalog.name = "My Catalog Service".to_string();

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let created = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            Some(&catalog.slug),
            None,
            "secret",
            "Catalog View Test",
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        let view = get_key(&db, &enc, &user_id, &created.service.id)
            .await
            .unwrap();

        assert_eq!(
            view.catalog_service_id.as_deref(),
            Some(catalog.id.as_str())
        );
        assert_eq!(
            view.catalog_service_name.as_deref(),
            Some("My Catalog Service")
        );
        assert_eq!(
            view.catalog_service_slug.as_deref(),
            Some(catalog.slug.as_str())
        );
    }

    // ── list_keys after revoke shows only active ────────────────────

    #[tokio::test]
    async fn list_keys_excludes_revoked_keys() {
        let Some(db) = connect_test_database("uks_list_revoked").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let first = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "secret-a",
            "Keep",
            Some("keep-svc"),
            Some("bearer"),
            Some("Authorization"),
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        let second = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.2"),
            "secret-b",
            "Delete",
            Some("delete-svc"),
            Some("bearer"),
            Some("Authorization"),
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        revoke_key(&db, &user_id, &user_id, &second.service.id)
            .await
            .unwrap();

        let keys = list_keys(
            &db,
            &enc,
            &user_id,
            &crate::services::platform_key_service::load_providers(&db)
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        // Revoked services have is_active=false. list_keys calls
        // list_user_services_with_sources which filters by is_active.
        let active_slugs: Vec<&str> = keys
            .iter()
            .filter(|k| k.is_active)
            .map(|k| k.slug.as_str())
            .collect();
        assert!(active_slugs.contains(&"keep-svc"));
        assert!(!active_slugs.contains(&"delete-svc"));
        let _ = first; // suppress unused warning
    }

    // ── auto_provision_no_auth_services ──────────────────────────────

    #[tokio::test]
    async fn auto_provision_creates_services_for_public_no_auth_catalog() {
        let Some(db) = connect_test_database("uks_auto_provision").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();

        // Insert a public, no-auth catalog service
        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("public-noauth-{}", uuid::Uuid::new_v4());
        catalog.auth_method = "none".to_string();
        catalog.requires_user_credential = false;
        catalog.visibility = "public".to_string();
        catalog.service_category = "connection".to_string();

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        auto_provision_no_auth_services(&db, &user_id)
            .await
            .unwrap();

        // Verify a UserService was created
        let services: Vec<UserService> = db
            .collection::<UserService>(USER_SERVICES)
            .find(doc! { "user_id": &user_id, "catalog_service_id": &catalog.id })
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();

        assert_eq!(services.len(), 1);
        assert_eq!(services[0].source.as_deref(), Some(AUTO_PROVISION_SOURCE));
        assert!(services[0].api_key_id.is_none());
    }

    #[tokio::test]
    async fn auto_provision_creates_services_for_public_internal_master_credential_catalog() {
        let Some(db) = connect_test_database("uks_auto_provision_master_credential").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("public-internal-master-{}", uuid::Uuid::new_v4());
        catalog.auth_method = "bearer".to_string();
        catalog.auth_key_name = "Authorization".to_string();
        catalog.requires_user_credential = false;
        catalog.visibility = "public".to_string();
        catalog.service_category = "internal".to_string();
        catalog.credential_encrypted = vec![1, 2, 3];

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        auto_provision_no_auth_services(&db, &user_id)
            .await
            .unwrap();

        let services: Vec<UserService> = db
            .collection::<UserService>(USER_SERVICES)
            .find(doc! { "user_id": &user_id, "catalog_service_id": &catalog.id })
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();

        assert_eq!(services.len(), 1);
        assert_eq!(services[0].source.as_deref(), Some(AUTO_PROVISION_SOURCE));
        assert!(services[0].api_key_id.is_none());
        assert_eq!(services[0].auth_method, "bearer");
        assert_eq!(services[0].auth_key_name, "Authorization");
    }

    #[tokio::test]
    async fn auto_provision_is_idempotent() {
        let Some(db) = connect_test_database("uks_auto_provision_idem").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("idem-noauth-{}", uuid::Uuid::new_v4());
        catalog.auth_method = "none".to_string();
        catalog.requires_user_credential = false;
        catalog.visibility = "public".to_string();
        catalog.service_category = "connection".to_string();

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        // Run twice
        auto_provision_no_auth_services(&db, &user_id)
            .await
            .unwrap();
        auto_provision_no_auth_services(&db, &user_id)
            .await
            .unwrap();

        // Still only one service
        let count = db
            .collection::<UserService>(USER_SERVICES)
            .count_documents(doc! { "user_id": &user_id, "catalog_service_id": &catalog.id })
            .await
            .unwrap();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn auto_provision_skips_services_with_spr() {
        let Some(db) = connect_test_database("uks_auto_provision_spr").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();

        // catalog: no-auth but has a ServiceProviderRequirement (master cred)
        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("spr-noauth-{}", uuid::Uuid::new_v4());
        catalog.auth_method = "none".to_string();
        catalog.requires_user_credential = false;
        catalog.visibility = "public".to_string();
        catalog.service_category = "internal".to_string();

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        // Insert SPR for this service
        use crate::models::service_provider_requirement::{
            COLLECTION_NAME as SERVICE_PROVIDER_REQUIREMENTS, ServiceProviderRequirement as Spr,
        };
        let spr = Spr {
            id: uuid::Uuid::new_v4().to_string(),
            service_id: catalog.id.clone(),
            provider_config_id: "some-provider".to_string(),
            required: true,
            scopes: None,
            injection_method: "bearer".to_string(),
            injection_key: Some("Authorization".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        db.collection::<Spr>(SERVICE_PROVIDER_REQUIREMENTS)
            .insert_one(&spr)
            .await
            .unwrap();

        auto_provision_no_auth_services(&db, &user_id)
            .await
            .unwrap();

        // No service should be created (SPR means it's not truly no-auth)
        let count = db
            .collection::<UserService>(USER_SERVICES)
            .count_documents(doc! { "user_id": &user_id })
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn auto_provision_skips_private_without_app_ids() {
        let Some(db) = connect_test_database("uks_auto_provision_private").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("private-noauth-{}", uuid::Uuid::new_v4());
        catalog.auth_method = "none".to_string();
        catalog.requires_user_credential = false;
        catalog.visibility = "private".to_string();
        catalog.developer_app_ids = None;
        catalog.service_category = "connection".to_string();

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        auto_provision_no_auth_services(&db, &user_id)
            .await
            .unwrap();

        let count = db
            .collection::<UserService>(USER_SERVICES)
            .count_documents(doc! { "user_id": &user_id })
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    // ── ensure_user_api_key_for_update integration ──────────────────

    #[tokio::test]
    async fn ensure_api_key_for_update_rotates_existing_credential() {
        let Some(db) = connect_test_database("uks_ensure_rotate").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        // Create a service with a credential
        let created = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "old-secret",
            "Rotate Test",
            Some("rotate-test"),
            Some("bearer"),
            Some("Authorization"),
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        let original_key_id = created.api_key.as_ref().unwrap().id.clone();

        // Rotate the credential
        let result = ensure_user_api_key_for_update(
            &db,
            &enc,
            &user_id,
            &created.service.id,
            None,
            Some("new-secret"),
            None,
            "Rotate Test",
            OauthClientCredentialsInput::None,
        )
        .await
        .unwrap();

        // Same key ID, just rotated
        assert_eq!(result.as_deref(), Some(original_key_id.as_str()));
    }

    #[tokio::test]
    async fn ensure_api_key_for_update_provisions_on_upgrade_from_none() {
        let Some(db) = connect_test_database("uks_ensure_provision").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        // Create a no-auth custom service
        let created = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "",
            "Upgrade Test",
            Some("upgrade-test"),
            Some("none"),
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        assert!(created.api_key.is_none());

        // Upgrade to bearer with credential
        let result = ensure_user_api_key_for_update(
            &db,
            &enc,
            &user_id,
            &created.service.id,
            Some("bearer"),
            Some("new-secret"),
            None,
            "Upgrade Test",
            OauthClientCredentialsInput::None,
        )
        .await
        .unwrap();

        // Should have provisioned a new api key
        assert!(result.is_some());
        let new_key_id = result.unwrap();
        let api_key =
            crate::services::user_api_key_service::get_api_key(&db, &user_id, &new_key_id)
                .await
                .unwrap();
        assert_eq!(api_key.credential_type, "bearer");
        assert_eq!(api_key.status, "active");
    }

    #[tokio::test]
    async fn ensure_api_key_for_update_replaces_dangling_oauth_reference() {
        let Some(db) = connect_test_database("uks_ensure_repair_dangling_oauth").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let provider = multi_conn_provider("oauth2");
        let catalog = multi_conn_catalog(&provider);
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let created = create_catalog_key(&db, &enc, &user_id, &catalog.slug, "OAuth repair")
            .await
            .unwrap();
        let missing_key_id = created.api_key.unwrap().id;
        db.collection::<UserService>(USER_SERVICES)
            .update_one(
                doc! { "_id": &created.service.id },
                doc! { "$set": { "is_active": false } },
            )
            .await
            .unwrap();
        // Reproduce legacy drift without using the production deletion path,
        // which now clears inactive references.
        db.collection::<UserApiKey>(USER_API_KEYS)
            .delete_one(doc! { "_id": &missing_key_id })
            .await
            .unwrap();

        let dangling_service = crate::services::user_service_service::get_user_service(
            &db,
            &user_id,
            &created.service.id,
        )
        .await
        .unwrap();
        crate::services::user_service_service::validate_update_inputs(
            &db,
            &user_id,
            &dangling_service,
            Some(&catalog.auth_method),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .expect("reconnect pre-validation must tolerate the missing child row");

        let replacement_id = ensure_user_api_key_for_update(
            &db,
            &enc,
            &user_id,
            &created.service.id,
            Some(&catalog.auth_method),
            None,
            None,
            "OAuth repair",
            OauthClientCredentialsInput::None,
        )
        .await
        .unwrap()
        .expect("reconnect should attach a replacement credential");

        assert_ne!(replacement_id, missing_key_id);
        let replacement =
            crate::services::user_api_key_service::get_api_key(&db, &user_id, &replacement_id)
                .await
                .unwrap();
        assert_eq!(replacement.credential_type, "oauth2");
        assert_eq!(replacement.status, "pending_auth");
        let repaired_service = crate::services::user_service_service::get_user_service(
            &db,
            &user_id,
            &created.service.id,
        )
        .await
        .unwrap();
        assert_eq!(
            repaired_service.api_key_id.as_deref(),
            Some(replacement_id.as_str())
        );
        assert!(!repaired_service.is_active);
    }

    #[tokio::test]
    async fn ensure_api_key_for_update_rejects_credential_while_auth_method_none() {
        let Some(db) = connect_test_database("uks_ensure_reject_cred_none").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        // Create a no-auth custom service
        let created = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "",
            "Reject Test",
            Some("reject-test"),
            Some("none"),
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        // Try to set credential without changing auth_method
        let err = ensure_user_api_key_for_update(
            &db,
            &enc,
            &user_id,
            &created.service.id,
            None,
            Some("secret"),
            None,
            "Reject Test",
            OauthClientCredentialsInput::None,
        )
        .await
        .expect_err("should reject credential while auth_method is none");

        assert!(matches!(err, AppError::BadRequest(ref m) if m.contains("auth_method")));
    }

    #[tokio::test]
    async fn ensure_api_key_for_update_nothing_when_no_changes() {
        let Some(db) = connect_test_database("uks_ensure_nothing").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let created = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "secret",
            "No Changes",
            Some("no-changes"),
            Some("bearer"),
            Some("Authorization"),
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        let original_key_id = created.api_key.as_ref().unwrap().id.clone();

        // Call with no credential and no auth_method change
        let result = ensure_user_api_key_for_update(
            &db,
            &enc,
            &user_id,
            &created.service.id,
            None,
            None,
            None,
            "No Changes",
            OauthClientCredentialsInput::None,
        )
        .await
        .unwrap();

        assert_eq!(result.as_deref(), Some(original_key_id.as_str()));
    }

    // ── revoke_key_if_pending ───────────────────────────────────────

    #[tokio::test]
    async fn revoke_key_if_pending_returns_false_for_active_key() {
        let Some(db) = connect_test_database("uks_revoke_pending_active").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let created = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "secret",
            "Active Key",
            Some("active-key"),
            Some("bearer"),
            Some("Authorization"),
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        // The key is already active, so revoke_key_if_pending should return false
        let result = revoke_key_if_pending(&db, &user_id, &user_id, &created.service.id)
            .await
            .unwrap();

        assert!(!result, "active key should not be revoked by if_pending");

        // Service should still be active
        let svc = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! { "_id": &created.service.id })
            .await
            .unwrap()
            .unwrap();
        assert!(svc.is_active);
    }

    #[tokio::test]
    async fn revoke_key_if_pending_returns_false_for_no_api_key() {
        let Some(db) = connect_test_database("uks_revoke_pending_no_ak").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        // Create no-auth service (no api_key_id)
        let created = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "",
            "No Auth",
            Some("no-auth"),
            Some("none"),
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        assert!(created.api_key.is_none());

        let result = revoke_key_if_pending(&db, &user_id, &user_id, &created.service.id)
            .await
            .unwrap();

        assert!(!result, "no api_key should return false");
    }

    // ── reconcile_provider_key_for_service_routing ───────────────────

    #[tokio::test]
    async fn reconcile_provider_key_noop_for_no_auth_service() {
        let Some(db) = connect_test_database("uks_reconcile_noauth").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let created = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "",
            "No Auth Reconcile",
            Some("noauth-reconcile"),
            Some("none"),
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        // Should be a no-op (no api_key to reconcile)
        reconcile_provider_key_for_service_routing(
            &db,
            &crate::test_utils::test_encryption_keys(),
            &user_id,
            &created.service.id,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn reconcile_provider_key_noop_for_service_with_credential() {
        let Some(db) = connect_test_database("uks_reconcile_has_cred").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let created = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "my-secret",
            "Has Cred Reconcile",
            Some("hascred-reconcile"),
            Some("bearer"),
            Some("Authorization"),
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        // Service has a credential stored; reconcile should be a no-op
        reconcile_provider_key_for_service_routing(
            &db,
            &crate::test_utils::test_encryption_keys(),
            &user_id,
            &created.service.id,
        )
        .await
        .unwrap();

        // Verify key is still active and unchanged
        let ak_id = created.api_key.as_ref().unwrap().id.clone();
        let api_key = crate::services::user_api_key_service::get_api_key(&db, &user_id, &ak_id)
            .await
            .unwrap();
        assert_eq!(api_key.status, "active");
    }

    // ── create_key: catalog with openapi spec URL inheritance ────────

    #[tokio::test]
    async fn create_key_catalog_inherits_openapi_spec_url() {
        let Some(db) = connect_test_database("uks_cat_spec_inherit").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("cat-spec-{}", uuid::Uuid::new_v4());
        catalog.openapi_spec_url = Some("https://catalog.example.com/openapi.json".to_string());

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let result = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            Some(&catalog.slug),
            None,
            "secret",
            "Spec Inherit",
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        assert_eq!(
            result.endpoint.openapi_spec_url.as_deref(),
            Some("https://catalog.example.com/openapi.json")
        );
    }

    #[tokio::test]
    async fn create_key_catalog_clears_openapi_spec_url() {
        let Some(db) = connect_test_database("uks_cat_spec_clear").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("cat-clear-{}", uuid::Uuid::new_v4());
        catalog.openapi_spec_url = Some("https://catalog.example.com/openapi.json".to_string());

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let result = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            Some(&catalog.slug),
            None,
            "secret",
            "Spec Clear",
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Clear,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        assert!(result.endpoint.openapi_spec_url.is_none());
    }

    // ── create_key: catalog with gateway_url requirement ────────────

    #[tokio::test]
    async fn create_key_catalog_requires_gateway_url() {
        let Some(db) = connect_test_database("uks_cat_gateway").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut provider = multi_conn_provider("api_key");
        provider.requires_gateway_url = true;

        let mut catalog = multi_conn_catalog(&provider);
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("cat-gw-{}", uuid::Uuid::new_v4());

        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        // Without endpoint_url, should fail for gateway_url provider
        let err = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            Some(&catalog.slug),
            None,
            "secret",
            "Gateway Required",
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .err()
        .expect("gateway_url provider without endpoint_url should fail");

        assert!(
            matches!(err, AppError::BadRequest(ref m) if m.contains("requires an endpoint URL"))
        );
    }

    #[tokio::test]
    async fn create_key_supabase_catalog_normalizes_project_url_and_snapshots_apikey_auth() {
        let Some(db) = connect_test_database("uks_cat_supabase").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut provider = multi_conn_provider("api_key");
        provider.slug = "supabase".to_string();
        provider.requires_gateway_url = true;

        let mut catalog = multi_conn_catalog(&provider);
        catalog.slug = "api-supabase".to_string();
        catalog.auth_method = "header".to_string();
        catalog.auth_key_name = "apikey".to_string();
        catalog.base_url = "https://project-ref.supabase.co/rest/v1".to_string();
        catalog.service_category = "connection".to_string();
        catalog.requires_user_credential = true;

        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let result = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            Some("api-supabase"),
            Some("https://127.0.0.1"),
            "sb_secret_test",
            "Personal Supabase",
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .expect("Supabase catalog connection should be created");

        assert_eq!(result.endpoint.url, "https://127.0.0.1/rest/v1");
        assert_eq!(result.service.auth_method, "header");
        assert_eq!(result.service.auth_key_name, "apikey");
        assert!(result.api_key.is_some());
    }

    // ── revoke_key: revoke a catalog-backed key ─────────────────────

    #[tokio::test]
    async fn revoke_key_catalog_backed_cleans_up_all_records() {
        let Some(db) = connect_test_database("uks_revoke_catalog").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("cat-revoke-{}", uuid::Uuid::new_v4());

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let created = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            Some(&catalog.slug),
            None,
            "secret",
            "Revoke Catalog",
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        revoke_key(&db, &user_id, &user_id, &created.service.id)
            .await
            .unwrap();

        // Endpoint deleted
        let ep_count = db
            .collection::<mongodb::bson::Document>(USER_ENDPOINTS)
            .count_documents(doc! { "_id": &created.endpoint.id })
            .await
            .unwrap();
        assert_eq!(ep_count, 0);

        // API key deleted
        let ak_count = db
            .collection::<mongodb::bson::Document>(USER_API_KEYS)
            .count_documents(doc! { "_id": &created.api_key.unwrap().id })
            .await
            .unwrap();
        assert_eq!(ak_count, 0);

        // Service deactivated
        let svc = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! { "_id": &created.service.id })
            .await
            .unwrap()
            .unwrap();
        assert!(!svc.is_active);
    }

    // ── create_key: catalog with token_exchange credential ──────────

    #[tokio::test]
    async fn create_key_catalog_token_exchange_with_valid_credential() {
        let Some(db) = connect_test_database("uks_cat_tokex").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut catalog = lark_bot_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("lark-bot-{}", uuid::Uuid::new_v4());

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let result = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            Some(&catalog.slug),
            None,
            r#"{"app_id":"cli_xxx","app_secret":"yyy"}"#,
            "Lark Bot",
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        assert!(result.api_key.is_some());
        assert_eq!(result.api_key.as_ref().unwrap().status, "active");
    }

    #[tokio::test]
    async fn create_key_catalog_token_exchange_rejects_bad_credential() {
        let Some(db) = connect_test_database("uks_cat_tokex_bad").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut catalog = lark_bot_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("lark-bot-bad-{}", uuid::Uuid::new_v4());

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        let err = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            Some(&catalog.slug),
            None,
            "just-a-string",
            "Lark Bot Bad",
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .err()
        .expect("token_exchange with bad credential should fail");

        assert!(matches!(err, AppError::BadRequest(_)));
    }

    // ── ensure_user_api_key_for_update: empty string credential ─────

    #[tokio::test]
    async fn ensure_api_key_for_update_rejects_empty_string_credential() {
        let Some(db) = connect_test_database("uks_ensure_empty_cred").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let created = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "secret",
            "Empty Cred",
            Some("empty-cred"),
            Some("bearer"),
            Some("Authorization"),
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        let err = ensure_user_api_key_for_update(
            &db,
            &enc,
            &user_id,
            &created.service.id,
            None,
            Some(""),
            None,
            "Empty Cred",
            OauthClientCredentialsInput::None,
        )
        .await
        .expect_err("empty string credential should be rejected");

        assert!(matches!(err, AppError::BadRequest(ref m) if m.contains("must not be empty")));
    }

    // ── create_key: custom with auth_key_name for query auth ────────

    #[tokio::test]
    async fn create_key_custom_http_query_auth_with_key_name() {
        let Some(db) = connect_test_database("uks_custom_query_auth").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let result = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "secret-key-value",
            "Query Auth Svc",
            Some("query-auth-svc"),
            Some("query"),
            Some("api_key"),
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        assert_eq!(result.service.auth_method, "query");
        assert_eq!(result.service.auth_key_name, "api_key");
        let ak = result.api_key.expect("query auth creates api key");
        assert_eq!(ak.credential_type, "api_key");
    }

    #[tokio::test]
    async fn create_key_custom_http_query_auth_empty_key_name_fails() {
        let Some(db) = connect_test_database("uks_custom_query_empty_kn").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let err = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "secret",
            "Query Empty Key",
            Some("query-empty-key"),
            Some("query"),
            Some(""),
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .err()
        .expect("query auth with empty key name should fail");

        assert!(matches!(err, AppError::ValidationError(_)));
    }

    // ── revoke_key: no-auth service without api_key ─────────────────

    #[tokio::test]
    async fn revoke_key_no_auth_service_cleans_up() {
        let Some(db) = connect_test_database("uks_revoke_noauth").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let created = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://127.0.0.1"),
            "",
            "No Auth Revoke",
            Some("noauth-revoke"),
            Some("none"),
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        assert!(created.api_key.is_none());

        revoke_key(&db, &user_id, &user_id, &created.service.id)
            .await
            .unwrap();

        // Endpoint deleted
        let ep_count = db
            .collection::<mongodb::bson::Document>(USER_ENDPOINTS)
            .count_documents(doc! { "_id": &created.endpoint.id })
            .await
            .unwrap();
        assert_eq!(ep_count, 0);

        // Service deactivated
        let svc = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! { "_id": &created.service.id })
            .await
            .unwrap()
            .unwrap();
        assert!(!svc.is_active);
    }

    // ── reconcile_stale_auto_provisions (via auto_provision) ────────

    #[tokio::test]
    async fn auto_provision_reconciles_stale_when_catalog_deactivated() {
        let Some(db) = connect_test_database("uks_reconcile_stale").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();

        // Create a public no-auth service
        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("stale-{}", uuid::Uuid::new_v4());
        catalog.auth_method = "none".to_string();
        catalog.requires_user_credential = false;
        catalog.visibility = "public".to_string();
        catalog.service_category = "connection".to_string();

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        // Auto-provision
        auto_provision_no_auth_services(&db, &user_id)
            .await
            .unwrap();

        let count = db
            .collection::<UserService>(USER_SERVICES)
            .count_documents(doc! { "user_id": &user_id, "catalog_service_id": &catalog.id })
            .await
            .unwrap();
        assert_eq!(count, 1);
        let original = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! { "user_id": &user_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            original.created_by.as_ref().unwrap().actor.kind,
            crate::models::service_change_event::HistoryActorKind::System
        );

        // Deactivate the catalog entry
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .update_one(
                doc! { "_id": &catalog.id },
                doc! { "$set": { "is_active": false } },
            )
            .await
            .unwrap();

        // Re-run auto-provision -- reconciliation should delete the stale service
        auto_provision_no_auth_services(&db, &user_id)
            .await
            .unwrap();

        let count = db
            .collection::<UserService>(USER_SERVICES)
            .count_documents(doc! { "user_id": &user_id, "catalog_service_id": &catalog.id })
            .await
            .unwrap();
        assert_eq!(count, 0, "stale auto-provisioned service should be deleted");
        use crate::models::service_change_event::{
            COLLECTION_NAME, HistoryActorKind, ServiceChangeEvent,
        };
        let rows: Vec<ServiceChangeEvent> = db
            .collection(COLLECTION_NAME)
            .find(doc! { "service_id": &original.id })
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert!(rows.iter().any(|e| e.action == "service.deleted"));
        assert!(
            rows.iter()
                .all(|e| e.actor.kind == HistoryActorKind::System)
        );
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .update_one(
                doc! { "_id": &catalog.id },
                doc! { "$set": { "is_active": true } },
            )
            .await
            .unwrap();
        auto_provision_no_auth_services(&db, &user_id)
            .await
            .unwrap();
        let replacement = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! { "user_id": &user_id })
            .await
            .unwrap()
            .unwrap();
        assert_ne!(original.id, replacement.id);
        assert_eq!(original.slug, replacement.slug);
        assert_eq!(
            db.collection::<ServiceChangeEvent>(COLLECTION_NAME)
                .count_documents(
                    doc! { "service_id": &replacement.id, "action": "service.created" }
                )
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn auto_provision_reconciles_stale_when_auth_method_changed() {
        let Some(db) = connect_test_database("uks_reconcile_auth_change").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("auth-change-{}", uuid::Uuid::new_v4());
        catalog.auth_method = "none".to_string();
        catalog.requires_user_credential = false;
        catalog.visibility = "public".to_string();
        catalog.service_category = "connection".to_string();

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        auto_provision_no_auth_services(&db, &user_id)
            .await
            .unwrap();

        // Change auth_method to bearer (no longer truly no-auth)
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .update_one(
                doc! { "_id": &catalog.id },
                doc! { "$set": { "auth_method": "bearer" } },
            )
            .await
            .unwrap();

        auto_provision_no_auth_services(&db, &user_id)
            .await
            .unwrap();

        let count = db
            .collection::<UserService>(USER_SERVICES)
            .count_documents(doc! { "user_id": &user_id, "catalog_service_id": &catalog.id })
            .await
            .unwrap();
        assert_eq!(
            count, 0,
            "service should be deleted after auth_method changed"
        );
    }

    #[tokio::test]
    async fn auto_provision_keeps_public_internal_master_credential_catalog() {
        let Some(db) = connect_test_database("uks_reconcile_keeps_master_credential").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("keep-master-{}", uuid::Uuid::new_v4());
        catalog.auth_method = "header".to_string();
        catalog.auth_key_name = "X-Platform-Key".to_string();
        catalog.requires_user_credential = false;
        catalog.visibility = "public".to_string();
        catalog.service_category = "internal".to_string();
        catalog.credential_encrypted = vec![1, 2, 3];

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        auto_provision_no_auth_services(&db, &user_id)
            .await
            .unwrap();
        auto_provision_no_auth_services(&db, &user_id)
            .await
            .unwrap();

        let services: Vec<UserService> = db
            .collection::<UserService>(USER_SERVICES)
            .find(doc! { "user_id": &user_id, "catalog_service_id": &catalog.id })
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();

        assert_eq!(services.len(), 1);
        assert_eq!(services[0].auth_method, "header");
        assert_eq!(services[0].auth_key_name, "X-Platform-Key");
        assert!(services[0].api_key_id.is_none());
    }

    // ── create and list: full round-trip with catalog ────────────────

    #[tokio::test]
    async fn list_keys_includes_catalog_service_metadata() {
        let Some(db) = connect_test_database("uks_list_catalog_meta").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();

        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("list-meta-{}", uuid::Uuid::new_v4());
        catalog.name = "Listed Catalog".to_string();

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();

        create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            Some(&catalog.slug),
            None,
            "secret",
            "Listed Key",
            None,
            None,
            None,
            None,
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        let keys = list_keys(
            &db,
            &enc,
            &user_id,
            &crate::services::platform_key_service::load_providers(&db)
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(
            keys[0].catalog_service_name.as_deref(),
            Some("Listed Catalog")
        );
        assert_eq!(
            keys[0].catalog_service_id.as_deref(),
            Some(catalog.id.as_str())
        );
    }

    // ── ensure_user_api_key_for_update: promote node_managed ────────

    #[tokio::test]
    async fn ensure_api_key_for_update_promotes_node_managed_to_bearer() {
        let Some(db) = connect_test_database("uks_ensure_promote").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let enc = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let node_id = uuid::Uuid::new_v4().to_string();
        insert_active_node(&db, &user_id, &node_id).await;

        // Create a node-managed service
        let created = create_key(
            &db,
            &enc,
            &user_id,
            &user_id,
            None,
            Some("https://api.example.com"),
            "",
            "Promote Test",
            Some("promote-test"),
            Some("bearer"),
            Some("Authorization"),
            Some(&node_id),
            None,
            None,
            OpenApiSpecUrlInput::Inherit,
            None,
            false,
            OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();

        let original_key = created.api_key.as_ref().unwrap();
        assert_eq!(original_key.credential_type, "node_managed");

        // Promote by supplying a credential
        let result = ensure_user_api_key_for_update(
            &db,
            &enc,
            &user_id,
            &created.service.id,
            None,
            Some("server-held-secret"),
            Some(&node_id),
            "Promote Test",
            OauthClientCredentialsInput::None,
        )
        .await
        .unwrap();

        assert_eq!(result.as_deref(), Some(original_key.id.as_str()));

        // Verify the key was promoted
        let promoted_key =
            crate::services::user_api_key_service::get_api_key(&db, &user_id, &original_key.id)
                .await
                .unwrap();
        assert_eq!(promoted_key.credential_type, "bearer");
    }

    #[tokio::test]
    async fn service_history_platform_binding_roundtrip_retains_key_and_safe_enum_changes() {
        use super::{create_platform_key, switch_credential_binding};
        use crate::models::service_change_event::{COLLECTION_NAME, ServiceChangeEvent};
        use crate::services::service_history::{context, relay};
        use crate::services::user_service_service;
        let db =
            crate::test_utils::connect_transaction_test_database("history_platform_binding").await;
        relay::ensure_indexes(&db).await.unwrap();
        let owner = uuid::Uuid::new_v4().to_string();
        db.collection("users")
            .insert_one(crate::test_utils::test_user(
                &owner,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let mut catalog = sample_catalog_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = format!("binding-{}", uuid::Uuid::new_v4());
        catalog.auth_method = "bearer".into();
        catalog.requires_user_credential = false;
        catalog.visibility = "public".into();
        catalog.service_category = "internal".into();
        catalog.credential_encrypted = vec![1, 2, 3];
        catalog.provider_config_id = None;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();
        let keys = crate::test_utils::test_encryption_keys();
        let result = create_platform_key(
            &db,
            &owner,
            &owner,
            &catalog.slug,
            "Binding",
            None,
            false,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            crate::services::platform_key_service::binding(&result.service),
            "platform"
        );
        let ctx = crate::models::service_change_event::HistoryContext {
            actor: crate::models::service_change_event::HistoryActor {
                kind: crate::models::service_change_event::HistoryActorKind::Person,
                id: owner.clone(),
                name: "Owner".into(),
                person_id: Some(owner.clone()),
                api_key_id: None,
                app_id: None,
            },
            change_group_id: uuid::Uuid::new_v4().to_string(),
            operation: "test_switch".into(),
        };
        context::scope(
            ctx,
            switch_credential_binding(
                &db,
                &keys,
                &owner,
                &result.service.id,
                false,
                Some("SECRET_BYOK"),
                OauthClientCredentialsInput::None,
            ),
        )
        .await
        .unwrap();
        let own = user_service_service::get_user_service(&db, &owner, &result.service.id)
            .await
            .unwrap();
        assert!(own.api_key_id.is_some());
        switch_credential_binding(
            &db,
            &keys,
            &owner,
            &own.id,
            true,
            None,
            OauthClientCredentialsInput::None,
        )
        .await
        .unwrap();
        let platform = user_service_service::get_user_service(&db, &owner, &own.id)
            .await
            .unwrap();
        assert_eq!(platform.api_key_id, own.api_key_id);
        let events: Vec<ServiceChangeEvent> = db
            .collection(COLLECTION_NAME)
            .find(doc! { "service_id": &own.id, "action": "service.credential_binding_changed" })
            .sort(doc! { "service_sequence": 1 })
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(events.len(), 2);
        let changes: Vec<_> = events
            .iter()
            .flat_map(|e| &e.changes)
            .filter(|c| c.field == "credential_binding")
            .collect();
        assert_eq!(changes[0].before, Some(serde_json::json!("platform")));
        assert_eq!(changes[0].after, Some(serde_json::json!("user")));
        assert_eq!(changes[1].before, Some(serde_json::json!("user")));
        assert_eq!(changes[1].after, Some(serde_json::json!("platform")));
        assert!(!serde_json::to_string(&events).unwrap().contains("SECRET"));
    }
}

#[cfg(test)]
mod credential_action_debug_tests {
    use super::UpdateCredentialAction;
    #[test]
    fn raw_credentials_never_appear_in_action_debug() {
        let secret = "distinctive-credential-action-089b6f";
        for action in [
            UpdateCredentialAction::Provision {
                credential_type: "bearer",
                credential: secret,
            },
            UpdateCredentialAction::Rotate { credential: secret },
            UpdateCredentialAction::Promote {
                credential_type: "api_key",
                credential: secret,
            },
        ] {
            assert!(!format!("{action:?}").contains(secret));
        }
    }
}
