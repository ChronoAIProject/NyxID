use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::mw::auth::AuthUser;
use crate::services::url_validation::{MAX_URL_LEN, validate_advisory_http_url, validate_base_url};
use crate::services::{audit_service, provider_service, user_credentials_service};

use super::catalog_authority::{self, CatalogAuthority};
use super::services_helpers::require_admin;

// --- Request / Response types ---

#[derive(Deserialize)]
pub struct CreateProviderRequest {
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    pub provider_type: String,
    pub credential_mode: Option<String>,
    // OAuth2 fields
    pub authorization_url: Option<String>,
    pub token_url: Option<String>,
    pub revocation_url: Option<String>,
    pub revocation: Option<RevocationConfigRequest>,
    pub default_scopes: Option<Vec<String>>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub supports_pkce: Option<bool>,
    pub authorization_nonce_required: Option<bool>,
    pub oauth_resource: Option<String>,
    // Device code flow fields
    pub device_code_url: Option<String>,
    pub device_token_url: Option<String>,
    pub device_verification_url: Option<String>,
    pub hosted_callback_url: Option<String>,
    // API key fields
    pub api_key_instructions: Option<String>,
    pub api_key_url: Option<String>,
    // Display
    pub icon_url: Option<String>,
    pub documentation_url: Option<String>,
    // Auth method
    pub token_endpoint_auth_method: Option<String>,
    pub token_request_encoding: Option<String>,
    pub oauth_request_headers: Option<std::collections::HashMap<String, String>>,
    pub supports_oauth_scopes: Option<bool>,
    // Generic OAuth edge case fields
    pub extra_auth_params: Option<std::collections::HashMap<String, String>>,
    pub device_code_format: Option<String>,
    pub client_id_param_name: Option<String>,
}

impl std::fmt::Debug for CreateProviderRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateProviderRequest")
            .field("name", &self.name)
            .field("slug", &self.slug)
            .field("provider_type", &self.provider_type)
            .field("client_id", &self.client_id.as_ref().map(|_| "[REDACTED]"))
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

#[derive(Deserialize)]
pub struct UpdateProviderRequest {
    pub client_assertion: Option<ClientAssertionRequest>,
    pub client_signing_key_pem: Option<zeroize::Zeroizing<String>>,
    pub expected_signing_kid: Option<String>,

    pub apex_profile: Option<ApexProfileRequest>,
    pub apex_api_key: Option<zeroize::Zeroizing<String>>,
    pub rotate_apex_signing_key: Option<bool>,
    pub retire_apex_previous_keys: Option<bool>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub is_active: Option<bool>,
    pub authorization_url: Option<String>,
    pub token_url: Option<String>,
    pub revocation_url: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub revocation: Option<Option<RevocationConfigRequest>>,
    pub default_scopes: Option<Vec<String>>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub supports_pkce: Option<bool>,
    pub authorization_nonce_required: Option<bool>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub oauth_resource: Option<Option<String>>,
    pub device_code_url: Option<String>,
    pub device_token_url: Option<String>,
    pub device_verification_url: Option<String>,
    pub hosted_callback_url: Option<String>,
    pub api_key_instructions: Option<String>,
    pub api_key_url: Option<String>,
    pub icon_url: Option<String>,
    pub documentation_url: Option<String>,
    pub credential_mode: Option<String>,
    pub token_endpoint_auth_method: Option<String>,
    pub token_request_encoding: Option<String>,
    pub oauth_request_headers: Option<std::collections::HashMap<String, String>>,
    pub supports_oauth_scopes: Option<bool>,
    pub extra_auth_params: Option<std::collections::HashMap<String, String>>,
    pub device_code_format: Option<String>,
    pub client_id_param_name: Option<String>,
    /// Explicitly remove stored platform OAuth client credentials. Cannot be
    /// combined with `client_id`/`client_secret` in the same request.
    pub clear_client_credentials: Option<bool>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientAssertionRequest {
    pub audience: Option<String>,
    #[serde(default = "default_client_assertion_lifetime")]
    pub lifetime_secs: i64,
}

fn default_client_assertion_lifetime() -> i64 {
    crate::models::provider_config::ClientAssertionConfig::default().lifetime_secs
}

impl From<ClientAssertionRequest> for crate::models::provider_config::ClientAssertionConfig {
    fn from(value: ClientAssertionRequest) -> Self {
        Self {
            audience: value.audience,
            lifetime_secs: value.lifetime_secs,
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct ApexProfileRequest {
    pub environment: crate::models::provider_config::ApexEnvironment,
    pub resource_origin: Option<String>,
    pub resources: Vec<ApexResourceRequest>,
    pub token_lifetime_secs: Option<i64>,
    #[serde(default)]
    pub refresh_supported: bool,
    #[serde(default)]
    pub revocation_supported: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ApexResourceRequest {
    pub catalog_service_id: String,
    pub sandbox_get_paths: Vec<String>,
    pub allowed_scopes: Vec<String>,
    #[serde(default)]
    pub default_scopes: Vec<String>,
}

impl From<ApexProfileRequest> for crate::models::provider_config::ApexProfile {
    fn from(value: ApexProfileRequest) -> Self {
        Self {
            environment: value.environment,
            resource_origin: value.resource_origin,
            resources: value
                .resources
                .into_iter()
                .map(|r| crate::models::provider_config::ApexResource {
                    catalog_service_id: r.catalog_service_id,
                    sandbox_get_paths: r.sandbox_get_paths,
                    allowed_scopes: r.allowed_scopes,
                    default_scopes: r.default_scopes,
                })
                .collect(),
            token_lifetime_secs: value.token_lifetime_secs,
            refresh_supported: value.refresh_supported,
            revocation_supported: value.revocation_supported,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct RevocationConfigRequest {
    #[serde(default)]
    pub effect_scope: Option<crate::models::provider_config::RevocationEffectScope>,
    #[serde(default = "crate::models::provider_config::default_request_encoding")]
    pub request_encoding: String,
    pub style: String,
    pub url: String,
    pub auth: String,
    #[serde(default)]
    pub revokes_grant: bool,
}

impl From<RevocationConfigRequest> for crate::models::provider_config::RevocationConfig {
    fn from(value: RevocationConfigRequest) -> Self {
        Self {
            effect_scope: value.effect_scope,
            request_encoding: value.request_encoding,
            style: value.style,
            url: value.url,
            auth: value.auth,
            revokes_grant: value.revokes_grant,
        }
    }
}

impl std::fmt::Debug for UpdateProviderRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateProviderRequest")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("is_active", &self.is_active)
            .field("client_id", &self.client_id.as_ref().map(|_| "[REDACTED]"))
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Validate slug format: lowercase alphanumeric and hyphens only, no
/// leading/trailing/consecutive hyphens.
fn validate_slug(slug: &str) -> AppResult<()> {
    if slug.is_empty() || slug.len() > 100 {
        return Err(AppError::ValidationError(
            "slug must be between 1 and 100 characters".to_string(),
        ));
    }
    let valid = slug
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !slug.contains("--");
    if !valid {
        return Err(AppError::ValidationError(
            "slug must contain only lowercase letters, digits, and hyphens (no leading/trailing/consecutive hyphens)".to_string(),
        ));
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct ProviderResponse {
    pub apex_profile: Option<ApexProfileResponse>,
    pub client_assertion: Option<ClientAssertionResponse>,
    pub apex_setup: Option<crate::services::apex_oauth_service::ApexSetup>,
    pub has_client_signing_key: bool,
    pub has_apex_api_key: bool,
    pub id: String,
    pub slug: String,
    pub name: String,
    pub description: Option<String>,
    pub provider_type: String,
    pub revocation: Option<RevocationConfigResponse>,
    pub has_oauth_config: bool,
    pub authorization_url: Option<String>,
    pub token_url: Option<String>,
    pub revocation_url: Option<String>,
    pub has_client_id: bool,
    pub has_client_secret: bool,
    pub default_scopes: Option<Vec<String>>,
    pub supports_pkce: bool,
    pub authorization_nonce_required: bool,
    pub oauth_resource: Option<String>,
    pub device_code_url: Option<String>,
    pub device_token_url: Option<String>,
    pub device_verification_url: Option<String>,
    pub hosted_callback_url: Option<String>,
    pub api_key_instructions: Option<String>,
    pub api_key_url: Option<String>,
    pub icon_url: Option<String>,
    pub documentation_url: Option<String>,
    pub is_active: bool,
    pub credential_mode: String,
    pub token_endpoint_auth_method: String,
    pub token_request_encoding: Option<String>,
    pub oauth_request_headers: std::collections::HashMap<String, String>,
    pub supports_oauth_scopes: bool,
    pub extra_auth_params: Option<std::collections::HashMap<String, String>>,
    pub device_code_format: String,
    pub client_id_param_name: Option<String>,
    pub requires_gateway_url: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Serialize)]
pub struct ClientAssertionResponse {
    pub audience: Option<String>,
    pub lifetime_secs: i64,
    pub revision: i64,
    pub signing_kid: String,
    pub public_jwks: Vec<serde_json::Value>,
}

impl From<&crate::models::provider_config::ClientAssertionConfig> for ClientAssertionResponse {
    fn from(value: &crate::models::provider_config::ClientAssertionConfig) -> Self {
        Self {
            audience: value.audience.clone(),
            lifetime_secs: value.lifetime_secs,
            revision: value.revision,
            signing_kid: value.signing_kid.clone(),
            public_jwks: value.public_jwks.clone(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ApexProfileResponse {
    pub environment: crate::models::provider_config::ApexEnvironment,
    pub resource_origin: Option<String>,
    pub resources: Vec<ApexResourceResponse>,
    pub token_lifetime_secs: Option<i64>,
    pub refresh_supported: bool,
    pub revocation_supported: bool,
}

#[derive(Debug, Serialize)]
pub struct ApexResourceResponse {
    pub catalog_service_id: String,
    pub sandbox_get_paths: Vec<String>,
    pub allowed_scopes: Vec<String>,
    pub default_scopes: Vec<String>,
}

impl From<&crate::models::provider_config::ApexProfile> for ApexProfileResponse {
    fn from(value: &crate::models::provider_config::ApexProfile) -> Self {
        Self {
            environment: value.environment.clone(),
            resource_origin: value.resource_origin.clone(),
            resources: value
                .resources
                .iter()
                .map(|r| ApexResourceResponse {
                    catalog_service_id: r.catalog_service_id.clone(),
                    sandbox_get_paths: r.sandbox_get_paths.clone(),
                    allowed_scopes: r.allowed_scopes.clone(),
                    default_scopes: r.default_scopes.clone(),
                })
                .collect(),
            token_lifetime_secs: value.token_lifetime_secs,
            refresh_supported: value.refresh_supported,
            revocation_supported: value.revocation_supported,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct RevocationConfigResponse {
    pub effect_scope: Option<crate::models::provider_config::RevocationEffectScope>,
    pub request_encoding: String,
    pub style: String,
    pub url: String,
    pub auth: String,
    pub revokes_grant: bool,
}

#[derive(Debug, Serialize)]
pub struct ProviderListResponse {
    pub providers: Vec<ProviderResponse>,
}

#[derive(Debug, Serialize)]
pub struct DeleteProviderResponse {
    pub message: String,
}

fn provider_to_response(p: crate::models::provider_config::ProviderConfig) -> ProviderResponse {
    let has_oauth_config = provider_has_oauth_config(&p);
    let revocation = crate::services::oauth_revocation::effective_revocation(&p);

    ProviderResponse {
        apex_profile: p.apex_profile.as_ref().map(Into::into),
        client_assertion: p.client_assertion.as_ref().map(Into::into),
        apex_setup: crate::services::apex_oauth_service::setup(&p),
        has_client_signing_key: p.client_signing_key_encrypted.is_some(),
        has_apex_api_key: p.apex_api_key_encrypted.is_some(),
        id: p.id,
        slug: p.slug,
        name: p.name,
        description: p.description,
        provider_type: p.provider_type,
        revocation: revocation.map(|revocation| RevocationConfigResponse {
            effect_scope: revocation.effect_scope,
            request_encoding: revocation.request_encoding,
            style: revocation.style,
            url: revocation.url,
            auth: revocation.auth,
            revokes_grant: revocation.revokes_grant,
        }),
        has_oauth_config,
        authorization_url: p.authorization_url,
        token_url: p.token_url,
        revocation_url: p.revocation_url,
        has_client_id: p.client_id_encrypted.is_some(),
        has_client_secret: p.client_secret_encrypted.is_some(),
        default_scopes: p.default_scopes,
        supports_pkce: p.supports_pkce,
        authorization_nonce_required: p.authorization_nonce_required,
        oauth_resource: p.oauth_resource.clone(),
        device_code_url: p.device_code_url,
        device_token_url: p.device_token_url,
        device_verification_url: p.device_verification_url,
        hosted_callback_url: p.hosted_callback_url,
        api_key_instructions: p.api_key_instructions,
        api_key_url: p.api_key_url,
        icon_url: p.icon_url,
        documentation_url: p.documentation_url,
        is_active: p.is_active,
        credential_mode: p.credential_mode,
        token_endpoint_auth_method: p.token_endpoint_auth_method,
        token_request_encoding: p.token_request_encoding,
        oauth_request_headers: p
            .oauth_request_headers
            .into_iter()
            .filter(|(name, value)| {
                crate::models::provider_config::is_public_oauth_header(name, value)
            })
            .collect(),
        supports_oauth_scopes: p.supports_oauth_scopes,
        extra_auth_params: p.extra_auth_params,
        device_code_format: p.device_code_format,
        client_id_param_name: p.client_id_param_name,
        requires_gateway_url: p.requires_gateway_url,
        created_at: p.created_at.to_rfc3339(),
        updated_at: p.updated_at.to_rfc3339(),
    }
}

/// Check whether a provider has enough configuration to start a connection flow.
///
/// - OAuth providers: true when their URLs and required credentials are set.
/// - Telegram widget providers: true when the bot username and bot token are set.
fn provider_has_oauth_config(p: &crate::models::provider_config::ProviderConfig) -> bool {
    if p.provider_type == "telegram_widget" {
        return p.client_secret_encrypted.is_some()
            && p.client_id_param_name.as_deref().is_some_and(|username| {
                provider_service::normalize_telegram_bot_username(username).is_ok()
            });
    }

    let has_urls = match p.provider_type.as_str() {
        "oauth2" => p.authorization_url.is_some() && p.token_url.is_some(),
        "device_code" => {
            p.authorization_url.is_some()
                && p.token_url.is_some()
                && p.device_code_url.is_some()
                && p.device_token_url.is_some()
        }
        _ => return false,
    };

    if !has_urls {
        return false;
    }

    if p.credential_mode == "user" {
        return true;
    }

    user_credentials_service::provider_has_admin_oauth_credentials(p)
}

// --- Handlers ---

/// GET /api/v1/providers
#[derive(Default, Deserialize)]
pub struct ListProvidersQuery {
    pub include_inactive: Option<bool>,
}

pub async fn list_providers(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(query): Query<ListProvidersQuery>,
) -> AppResult<Json<ProviderListResponse>> {
    let providers = if query.include_inactive == Some(true) {
        let authority = catalog_authority::require_catalog_writer(&state, &auth_user).await?;
        let filter = if authority == CatalogAuthority::Admin {
            mongodb::bson::doc! {}
        } else {
            mongodb::bson::doc! {"$or": [{"is_active": true}, {"created_by": auth_user.user_id.to_string()}]}
        };
        provider_service::list_providers_filtered(&state.db, filter).await?
    } else {
        provider_service::list_providers(&state.db).await?
    };

    let items: Vec<ProviderResponse> = providers.into_iter().map(provider_to_response).collect();

    Ok(Json(ProviderListResponse { providers: items }))
}

/// POST /api/v1/providers
pub async fn create_provider(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<CreateProviderRequest>,
) -> AppResult<Json<ProviderResponse>> {
    let authority = catalog_authority::require_catalog_writer(&state, &auth_user).await?;
    if authority == CatalogAuthority::CatalogManager {
        catalog_authority::check_provider_create(&body)?;
    }

    if body.name.is_empty() || body.slug.is_empty() {
        return Err(AppError::ValidationError(
            "name and slug are required".to_string(),
        ));
    }

    if body.name.len() > 200 {
        return Err(AppError::ValidationError(
            "name exceeds maximum length of 200 characters".to_string(),
        ));
    }

    // Validate slug format
    validate_slug(&body.slug)?;

    // Validate provider_type
    let valid_types = ["oauth2", "api_key", "device_code", "telegram_widget"];
    if !valid_types.contains(&body.provider_type.as_str()) {
        return Err(AppError::ValidationError(format!(
            "provider_type must be one of: {}",
            valid_types.join(", ")
        )));
    }
    let revocation = body.revocation.clone().map(Into::into).or_else(|| {
        body.revocation_url
            .as_ref()
            .map(|url| crate::models::provider_config::RevocationConfig {
                effect_scope: None,
                request_encoding: "form".to_string(),
                style: "rfc7009".to_string(),
                url: url.clone(),
                auth: "inherit".to_string(),
                revokes_grant: false,
            })
    });
    if let Some(config) = revocation.as_ref() {
        provider_service::validate_revocation_config(&body.provider_type, config).await?;
    }
    // Defense-in-depth: service layer also validates credential_mode
    let credential_mode = body.credential_mode.as_deref().unwrap_or("admin");
    let valid_credential_modes = ["admin", "user", "both"];
    if !valid_credential_modes.contains(&credential_mode) {
        return Err(AppError::ValidationError(format!(
            "credential_mode must be one of: {}",
            valid_credential_modes.join(", ")
        )));
    }
    if body.provider_type == "telegram_widget" && credential_mode != "admin" {
        return Err(AppError::ValidationError(
            "telegram_widget providers only support credential_mode=admin".to_string(),
        ));
    }
    if body.provider_type == "api_key" && credential_mode != "admin" {
        return Err(AppError::ValidationError(
            "credential_mode only applies to oauth2/device_code providers; omit it or set \"admin\" for api_key providers".to_string(),
        ));
    }

    let token_endpoint_auth_method = body
        .token_endpoint_auth_method
        .as_deref()
        .unwrap_or("client_secret_post");
    crate::services::oauth_flow::validate_client_authentication(
        &body.provider_type,
        token_endpoint_auth_method,
        body.supports_pkce.unwrap_or(false),
        body.client_secret.is_some(),
    )?;

    provider_service::validate_oauth_request_options(
        body.token_request_encoding.as_deref(),
        body.oauth_request_headers.as_ref(),
    )?;

    if let Some(ref format) = body.device_code_format
        && !["rfc8628", "openai"].contains(&format.as_str())
    {
        return Err(AppError::ValidationError(
            "device_code_format must be 'rfc8628' or 'openai'".to_string(),
        ));
    }

    validate_display_urls(
        body.icon_url.as_deref(),
        body.documentation_url.as_deref(),
        body.api_key_url.as_deref(),
    )?;

    let user_id_str = auth_user.user_id.to_string();

    let oauth_config = if body.provider_type == "oauth2" {
        let authorization_url = body.authorization_url.as_ref().ok_or_else(|| {
            AppError::ValidationError(
                "authorization_url is required for OAuth2 providers".to_string(),
            )
        })?;
        let token_url = body.token_url.as_ref().ok_or_else(|| {
            AppError::ValidationError("token_url is required for OAuth2 providers".to_string())
        })?;

        // SSRF validation on OAuth provider URLs
        validate_base_url(authorization_url)?;
        validate_base_url(token_url)?;

        let client_id = body.client_id.clone();
        let client_secret = body.client_secret.clone();
        let has_client_id = client_id.is_some();
        let has_client_secret = client_secret.is_some();

        if credential_mode == "admin" {
            if !has_client_id {
                return Err(AppError::ValidationError(
                    "client_id is required for OAuth2 providers in admin mode".to_string(),
                ));
            }
            if !has_client_secret && token_endpoint_auth_method != "none" {
                return Err(AppError::ValidationError(
                    "client_secret is required for OAuth2 providers in admin mode".to_string(),
                ));
            }
        } else if token_endpoint_auth_method != "none" && has_client_id != has_client_secret {
            return Err(AppError::ValidationError(
                "OAuth2 admin fallback credentials must include both client_id and client_secret"
                    .to_string(),
            ));
        }

        Some(provider_service::OAuthProviderInput {
            authorization_url: authorization_url.clone(),
            token_url: token_url.clone(),
            revocation_url: body.revocation_url.clone(),
            default_scopes: body.default_scopes.clone(),
            client_id,
            client_secret,
            supports_pkce: body.supports_pkce.unwrap_or(false),
        })
    } else {
        None
    };

    let device_code_config = if body.provider_type == "device_code" {
        let authorization_url = body.authorization_url.as_ref().ok_or_else(|| {
            AppError::ValidationError(
                "authorization_url is required for device_code providers".to_string(),
            )
        })?;
        let token_url = body.token_url.as_ref().ok_or_else(|| {
            AppError::ValidationError("token_url is required for device_code providers".to_string())
        })?;
        let device_code_url = body.device_code_url.as_ref().ok_or_else(|| {
            AppError::ValidationError(
                "device_code_url is required for device_code providers".to_string(),
            )
        })?;
        let device_token_url = body.device_token_url.as_ref().ok_or_else(|| {
            AppError::ValidationError(
                "device_token_url is required for device_code providers".to_string(),
            )
        })?;

        // SSRF validation on all URLs
        validate_base_url(authorization_url)?;
        validate_base_url(token_url)?;
        validate_base_url(device_code_url)?;
        validate_base_url(device_token_url)?;
        if let Some(ref url) = body.device_verification_url {
            validate_base_url(url)?;
        }
        if let Some(ref url) = body.hosted_callback_url {
            validate_base_url(url)?;
        }

        let client_id = body.client_id.clone();
        if credential_mode == "admin" && client_id.is_none() {
            return Err(AppError::ValidationError(
                "client_id is required for device_code providers in admin mode".to_string(),
            ));
        }
        if body.client_secret.is_some() && client_id.is_none() {
            return Err(AppError::ValidationError(
                "client_id is required when setting a device_code client_secret".to_string(),
            ));
        }

        Some(provider_service::DeviceCodeProviderInput {
            authorization_url: authorization_url.clone(),
            token_url: token_url.clone(),
            device_code_url: device_code_url.clone(),
            device_token_url: device_token_url.clone(),
            device_verification_url: body.device_verification_url.clone(),
            hosted_callback_url: body.hosted_callback_url.clone(),
            default_scopes: body.default_scopes.clone(),
            client_id,
            client_secret: body.client_secret.clone(),
            supports_pkce: body.supports_pkce.unwrap_or(true),
        })
    } else {
        None
    };

    let api_key_config = if body.provider_type == "api_key" {
        Some(provider_service::ApiKeyProviderInput {
            api_key_instructions: body.api_key_instructions.clone(),
            api_key_url: body.api_key_url.clone(),
        })
    } else {
        None
    };

    let telegram_widget_config = if body.provider_type == "telegram_widget" {
        let bot_token = body.client_secret.as_ref().ok_or_else(|| {
            AppError::ValidationError(
                "Bot token (client_secret) is required for telegram_widget providers".to_string(),
            )
        })?;
        if bot_token.is_empty() {
            return Err(AppError::ValidationError(
                "Bot token (client_secret) must not be empty for telegram_widget providers"
                    .to_string(),
            ));
        }
        let bot_username = body.client_id_param_name.as_ref().ok_or_else(|| {
            AppError::ValidationError(
                "Bot username (client_id_param_name) is required for telegram_widget providers"
                    .to_string(),
            )
        })?;
        if bot_username.is_empty() {
            return Err(AppError::ValidationError(
                "Bot username must not be empty for telegram_widget providers".to_string(),
            ));
        }
        Some(provider_service::TelegramWidgetProviderInput {
            bot_token: bot_token.clone(),
            bot_username: bot_username.clone(),
        })
    } else {
        None
    };

    let provider = provider_service::create_provider_with_revocation(
        &state.db,
        &state.encryption_keys,
        &body.name,
        &body.slug,
        &body.provider_type,
        credential_mode,
        token_endpoint_auth_method,
        oauth_config,
        api_key_config,
        device_code_config,
        telegram_widget_config,
        body.description.as_deref(),
        body.icon_url.as_deref(),
        body.documentation_url.as_deref(),
        &user_id_str,
        body.extra_auth_params,
        body.device_code_format.as_deref(),
        body.client_id_param_name.as_deref(),
        revocation,
        body.token_request_encoding,
        body.oauth_request_headers.unwrap_or_default(),
        body.supports_oauth_scopes.unwrap_or(true),
        body.authorization_nonce_required.unwrap_or(false),
        body.oauth_resource,
    )
    .await?;

    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "provider_created",
        Some(serde_json::json!({
            "provider_id": &provider.id,
            "slug": &provider.slug,
            "authority": authority.as_str(),
        })),
    );

    Ok(Json(provider_to_response(provider)))
}

/// GET /api/v1/providers/{provider_id}
pub async fn get_provider(
    State(state): State<AppState>,
    _auth_user: AuthUser,
    Path(provider_id): Path<String>,
) -> AppResult<Json<ProviderResponse>> {
    let provider = provider_service::get_provider(&state.db, &provider_id).await?;
    Ok(Json(provider_to_response(provider)))
}

/// Links shown to users must be absolute http(s) URLs without credentials,
/// whichever client wrote them. An empty value clears the field.
fn validate_display_urls(
    icon_url: Option<&str>,
    documentation_url: Option<&str>,
    api_key_url: Option<&str>,
) -> AppResult<()> {
    for (field, value) in [
        ("icon_url", icon_url),
        ("documentation_url", documentation_url),
        ("api_key_url", api_key_url),
    ] {
        if let Some(url) = value.map(str::trim).filter(|url| !url.is_empty()) {
            validate_advisory_http_url(url, field, MAX_URL_LEN)?;
        }
    }
    Ok(())
}

/// PUT /api/v1/providers/{provider_id}
pub async fn update_provider(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(provider_id): Path<String>,
    Json(body): Json<UpdateProviderRequest>,
) -> AppResult<Json<ProviderResponse>> {
    let authority = catalog_authority::require_catalog_writer(&state, &auth_user).await?;
    // A Catalog Manager's write applies only to the version it was checked against.
    let mut checked_snapshot = None;
    if authority == CatalogAuthority::CatalogManager {
        let (provider, snapshot) =
            provider_service::observe_provider(&state.db, &provider_id).await?;
        catalog_authority::check_provider_update(
            &state,
            &auth_user.user_id.to_string(),
            &provider,
            &body,
        )
        .await?;
        checked_snapshot = Some(snapshot);
    }

    // SSRF validation on URLs if provided
    if let Some(ref url) = body.authorization_url {
        validate_base_url(url)?;
    }
    if let Some(ref url) = body.token_url {
        validate_base_url(url)?;
    }
    if body.revocation.is_none()
        && let Some(ref url) = body.revocation_url
    {
        provider_service::validate_revocation_url(url).await?;
    }
    if let Some(ref url) = body.device_code_url
        && !url.is_empty()
    {
        validate_base_url(url)?;
    }
    if let Some(ref url) = body.device_token_url
        && !url.is_empty()
    {
        validate_base_url(url)?;
    }
    if let Some(ref url) = body.device_verification_url
        && !url.is_empty()
    {
        validate_base_url(url)?;
    }
    if let Some(ref url) = body.hosted_callback_url
        && !url.is_empty()
    {
        validate_base_url(url)?;
    }
    validate_display_urls(
        body.icon_url.as_deref(),
        body.documentation_url.as_deref(),
        body.api_key_url.as_deref(),
    )?;

    if body.client_assertion.is_some()
        || body.client_signing_key_pem.is_some()
        || body.expected_signing_kid.is_some()
        || body.apex_profile.is_some()
        || body.apex_api_key.is_some()
        || body.rotate_apex_signing_key.is_some()
        || body.retire_apex_previous_keys.is_some()
    {
        require_admin(&state, &auth_user).await?;
    }
    let updates = provider_service::ProviderUpdateInput {
        client_assertion: body.client_assertion.map(Into::into),
        client_signing_key_pem: body.client_signing_key_pem,
        expected_signing_kid: body.expected_signing_kid,
        apex_profile: body.apex_profile.map(Into::into),
        apex_api_key: body.apex_api_key,
        rotate_apex_signing_key: body.rotate_apex_signing_key,
        retire_apex_previous_keys: body.retire_apex_previous_keys,
        name: body.name,
        description: body.description,
        is_active: body.is_active,
        authorization_url: body.authorization_url,
        token_url: body.token_url,
        revocation_url: body.revocation_url,
        revocation: body.revocation.map(|revocation| revocation.map(Into::into)),
        default_scopes: body.default_scopes,
        client_id: body.client_id,
        client_secret: body.client_secret,
        supports_pkce: body.supports_pkce,
        authorization_nonce_required: body.authorization_nonce_required,
        oauth_resource: body.oauth_resource,
        device_code_url: body.device_code_url,
        device_token_url: body.device_token_url,
        device_verification_url: body.device_verification_url,
        hosted_callback_url: body.hosted_callback_url,
        api_key_instructions: body.api_key_instructions,
        api_key_url: body.api_key_url,
        icon_url: body.icon_url,
        documentation_url: body.documentation_url,
        credential_mode: body.credential_mode,
        token_endpoint_auth_method: body.token_endpoint_auth_method,
        token_request_encoding: body.token_request_encoding,
        oauth_request_headers: body.oauth_request_headers,
        supports_oauth_scopes: body.supports_oauth_scopes,
        extra_auth_params: body.extra_auth_params,
        device_code_format: body.device_code_format,
        client_id_param_name: body.client_id_param_name,
        clear_client_credentials: body.clear_client_credentials,
    };
    let cleared_credentials = updates.clear_client_credentials == Some(true);
    let set_client_credentials = updates.client_id.is_some() || updates.client_secret.is_some();

    let updated = match checked_snapshot {
        Some(snapshot) => {
            provider_service::update_provider_if_observed(
                &state.db,
                &state.encryption_keys,
                &provider_id,
                updates,
                snapshot,
            )
            .await?
        }
        None => {
            provider_service::update_provider(
                &state.db,
                &state.encryption_keys,
                &provider_id,
                updates,
            )
            .await?
        }
    };

    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "provider_updated",
        Some(serde_json::json!({
            "provider_id": &provider_id,
            "cleared_client_credentials": cleared_credentials,
            "set_client_credentials": set_client_credentials,
            "authority": authority.as_str(),
        })),
    );

    Ok(Json(provider_to_response(updated)))
}

/// DELETE /api/v1/providers/{provider_id}
pub async fn delete_provider(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(provider_id): Path<String>,
) -> AppResult<Json<DeleteProviderResponse>> {
    require_admin(&state, &auth_user).await?;

    provider_service::delete_provider(&state.db, &provider_id).await?;

    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "provider_deleted",
        Some(serde_json::json!({ "provider_id": &provider_id })),
    );

    Ok(Json(DeleteProviderResponse {
        message: "Provider deactivated and user tokens revoked".to_string(),
    }))
}

/// Admin inventory includes both canonical links and legacy requirements.
pub async fn list_linked_services(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(provider_id): Path<String>,
) -> AppResult<Json<super::services::ServiceListResponse>> {
    let authority = catalog_authority::require_catalog_writer(&state, &auth_user).await?;
    let caller_id = auth_user.user_id.to_string();
    let services =
        crate::services::provider_link_service::list_linked(&state.db, &provider_id).await?;
    // Catalog Managers see public rows and their own, without the Admin-only
    // credential inspection.
    let (services, inspection_keys): (Vec<_>, _) = match authority {
        CatalogAuthority::Admin => (services, Some(state.encryption_keys.as_ref())),
        CatalogAuthority::CatalogManager | CatalogAuthority::ToolsManager => (
            services
                .into_iter()
                .filter(|service| {
                    service.visibility != "private" || service.created_by == caller_id
                })
                .collect(),
            None,
        ),
    };
    let eligible =
        crate::services::tools_manager_service::eligible_manager_tool_ids(&state.db, &services)
            .await?;
    let mut responses = Vec::with_capacity(services.len());
    for service in services {
        let can_manage = eligible.contains(&service.id);
        responses.push(
            super::services_helpers::service_to_response_with_known_eligibility(
                inspection_keys,
                service,
                None,
                can_manage,
            )
            .await,
        );
    }
    Ok(Json(super::services::ServiceListResponse {
        services: responses,
    }))
}

pub async fn link_service(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path((provider_id, service_id)): Path<(String, String)>,
) -> AppResult<Json<super::services::ServiceResponse>> {
    let authority = catalog_authority::require_catalog_writer(&state, &auth_user).await?;
    let target = super::services_helpers::fetch_service(&state, &service_id).await?;
    if target.offering_kind == crate::models::downstream_service::OfferingKind::Tool {
        return Err(AppError::Forbidden(
            "Tools must remain provider-less".into(),
        ));
    }
    if authority == CatalogAuthority::CatalogManager {
        let caller_id = auth_user.user_id.to_string();
        catalog_authority::check_owned_provider(&state, &caller_id, &provider_id).await?;
        let service = super::services_helpers::fetch_service(&state, &service_id).await?;
        if service.created_by != caller_id {
            return Err(AppError::Forbidden(
                "A Catalog Manager can only link services they created; ask an Admin".to_string(),
            ));
        }
    }
    let mutation_authority = crate::services::catalog_mutation_service::Authority {
        actor: audit_service::AuditActor::from_auth_user(&auth_user),
        first_party_human: true,
        privileged_mfa_denied: super::admin_helpers::privileged_mfa_denied(&state, &auth_user),
        admin_required: authority == CatalogAuthority::Admin,
        catalog_base_aliases: state.config.domain_aliases.base_urls.clone(),
        catalog_base_url: state.config.base_url.clone(),
    };
    Box::pin(crate::services::provider_link_service::link_with_authority(
        &state.db,
        &provider_id,
        &service_id,
        None,
        Some((&target, &mutation_authority)),
    ))
    .await?;
    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "service_provider_linked",
        Some(serde_json::json!({
            "service_id": &service_id,
            "provider_id": &provider_id,
            "authority": authority.as_str(),
        })),
    );
    let service = super::services_helpers::fetch_service(&state, &service_id).await?;
    Ok(Json(
        super::services_helpers::service_to_response_with_eligibility(
            &state.db,
            Some(&state.encryption_keys),
            service,
            None,
        )
        .await?,
    ))
}

/// APEX client keys are a separate trust domain from NyxID login/OIDC keys.
pub async fn apex_jwks(
    State(state): State<AppState>,
    Path(provider_id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let provider = provider_service::get_provider(&state.db, &provider_id).await?;
    if !provider.is_active
        || provider.apex_profile.is_none()
        || provider.client_signing_key_encrypted.is_none()
    {
        return Err(AppError::NotFound("APEX client JWKS not found".into()));
    }
    let assertion = provider
        .client_assertion
        .filter(|c| !c.signing_kid.is_empty() && !c.public_jwks.is_empty())
        .ok_or_else(|| AppError::NotFound("APEX client JWKS not found".into()))?;
    let keys: Vec<_> = assertion.public_jwks.into_iter().map(|j| serde_json::json!({"kty":j["kty"],"crv":j["crv"],"x":j["x"],"y":j["y"],"kid":j["kid"],"use":"sig","alg":"ES256"})).collect();
    Ok(Json(serde_json::json!({"keys":keys})))
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::{UpdateProviderRequest, provider_has_oauth_config, provider_to_response};
    use crate::models::provider_config::{ProviderConfig, RevocationConfig};

    #[test]
    fn signed_client_dtos_reject_server_owned_request_fields_and_project_responses() {
        let request: UpdateProviderRequest = serde_json::from_value(serde_json::json!({
            "client_assertion":{"audience":"https://fixture.example/token"},
            "apex_profile":{"environment":"sandbox","resources":[]}
        }))
        .unwrap();
        assert_eq!(
            request.client_assertion.as_ref().unwrap().lifetime_secs,
            120
        );
        for (name, value) in [
            ("revision", serde_json::json!(4)),
            ("public_jwks", serde_json::json!([])),
            ("signing_kid", serde_json::json!("fake-kid")),
        ] {
            let mut settings = serde_json::json!({"audience":"https://fixture.example/token"});
            settings[name] = value;
            assert!(
                serde_json::from_value::<UpdateProviderRequest>(
                    serde_json::json!({"client_assertion":settings})
                )
                .is_err()
            );
        }
        let mut provider = make_provider("oauth2");
        provider.client_assertion = request.client_assertion.map(Into::into);
        provider.apex_profile = request.apex_profile.map(Into::into);
        let response = serde_json::to_value(provider_to_response(provider)).unwrap();
        let settings = response["client_assertion"].as_object().unwrap();
        assert_eq!(settings.len(), 5);
        for name in [
            "audience",
            "lifetime_secs",
            "revision",
            "public_jwks",
            "signing_kid",
        ] {
            assert!(settings.contains_key(name));
        }
        assert_eq!(
            response["apex_profile"],
            serde_json::json!({
                "environment":"sandbox", "resource_origin":null,"resources":[],
                "token_lifetime_secs":null,"refresh_supported":false,"revocation_supported":false
            })
        );
        assert!(response.get("client_signing_key_encrypted").is_none());
    }

    fn make_provider(provider_type: &str) -> ProviderConfig {
        ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: "provider-1".to_string(),
            slug: "provider-1".to_string(),
            name: "Provider".to_string(),
            description: None,
            provider_type: provider_type.to_string(),
            authorization_url: Some("https://auth.example.com/authorize".to_string()),
            token_url: Some("https://auth.example.com/token".to_string()),
            revocation_url: None,
            revocation: None,
            default_scopes: None,
            client_id_encrypted: Some(vec![1, 2, 3]),
            client_secret_encrypted: Some(vec![4, 5, 6]),
            supports_pkce: true,
            device_code_url: Some("https://auth.example.com/device".to_string()),
            device_token_url: Some("https://auth.example.com/device/token".to_string()),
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

    #[tokio::test]
    async fn oauth_headers_stored_before_validation_never_reach_non_admins() {
        use crate::models::provider_config::COLLECTION_NAME;
        use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
        use crate::test_utils::{connect_test_database, test_app_state, test_auth_user, test_user};
        use mongodb::bson::{self, doc};
        let db = connect_test_database("oauth_header_privacy")
            .await
            .expect("MongoDB required");
        let user_id = uuid::Uuid::new_v4().to_string();
        let user = test_user(&user_id, UserType::Person);
        assert!(!user.is_admin);
        db.collection::<User>(USERS).insert_one(user).await.unwrap();
        let provider = make_provider("oauth2");
        let mut stored = bson::to_document(&provider).unwrap();
        stored.insert(
            "oauth_request_headers",
            doc! {
                "X-API-Key": "private-header-sentinel",
                "Notion-Version": "2022-06-28",
                "Anthropic-Version": "private-version-sentinel",
            },
        );
        db.collection::<bson::Document>(COLLECTION_NAME)
            .insert_one(stored)
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        let response = super::list_providers(
            axum::extract::State(state.clone()),
            test_auth_user(&user_id),
            axum::extract::Query(super::ListProvidersQuery::default()),
        )
        .await
        .unwrap();
        assert_eq!(response.0.providers.len(), 1);
        let json = serde_json::to_string(&response.0).unwrap();
        assert!(!json.contains("private-header-sentinel"));
        assert!(!json.contains("private-version-sentinel"));
        assert_eq!(response.0.providers[0].oauth_request_headers.len(), 1);
        assert_eq!(
            response.0.providers[0].oauth_request_headers["Notion-Version"],
            "2022-06-28"
        );
        super::provider_service::seed_default_providers(&db, &state.encryption_keys)
            .await
            .unwrap();
        let cleaned = db
            .collection::<bson::Document>(COLLECTION_NAME)
            .find_one(doc! { "_id": &provider.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            cleaned.get_document("oauth_request_headers").unwrap(),
            &doc! { "Notion-Version": "2022-06-28" }
        );
    }

    #[test]
    fn oauth_header_model_rejects_unsafe_writes_and_redacts_debug() {
        let mut provider = make_provider("oauth2");
        for (name, value) in [
            ("X-API-Key", "private-sentinel"),
            ("Notion-Version", "private-sentinel"),
        ] {
            provider.oauth_request_headers =
                std::collections::HashMap::from([(name.into(), value.into())]);
            assert!(mongodb::bson::to_document(&provider).is_err());
            assert!(!format!("{provider:?}").contains(value));
            assert!(
                provider_to_response(provider.clone())
                    .oauth_request_headers
                    .is_empty()
            );
        }
    }

    #[test]
    fn edit_response_includes_saved_endpoints_and_credential_presence_only() {
        let response = serde_json::to_value(provider_to_response(make_provider("oauth2"))).unwrap();
        assert_eq!(
            response["authorization_url"],
            "https://auth.example.com/authorize"
        );
        assert_eq!(response["token_url"], "https://auth.example.com/token");
        assert_eq!(response["has_client_id"], true);
        assert_eq!(response["has_client_secret"], true);
        for secret in [
            "client_id",
            "client_secret",
            "client_id_encrypted",
            "client_secret_encrypted",
        ] {
            assert!(response.get(secret).is_none());
        }
    }

    #[test]
    fn oauth2_requires_a_client_secret_to_be_connectable() {
        let mut provider = make_provider("oauth2");
        provider.client_secret_encrypted = None;

        assert!(!provider_has_oauth_config(&provider));
    }

    #[test]
    fn device_code_provider_can_be_configured_without_a_client_secret() {
        let mut provider = make_provider("device_code");
        provider.client_secret_encrypted = None;

        assert!(provider_has_oauth_config(&provider));
    }

    #[test]
    fn both_mode_requires_admin_credentials_for_shared_connectability() {
        let mut provider = make_provider("oauth2");
        provider.credential_mode = "both".to_string();
        provider.client_id_encrypted = None;
        provider.client_secret_encrypted = None;

        assert!(!provider_has_oauth_config(&provider));
    }

    #[test]
    fn user_mode_only_needs_oauth_urls() {
        let mut provider = make_provider("oauth2");
        provider.credential_mode = "user".to_string();
        provider.client_id_encrypted = None;
        provider.client_secret_encrypted = None;

        assert!(provider_has_oauth_config(&provider));
    }

    #[test]
    fn telegram_widget_requires_bot_username() {
        let mut provider = make_provider("telegram_widget");
        provider.client_id_param_name = None;

        assert!(!provider_has_oauth_config(&provider));
    }

    #[test]
    fn telegram_widget_requires_bot_token() {
        let mut provider = make_provider("telegram_widget");
        provider.client_id_param_name = Some("NyxIdBot".to_string());
        provider.client_secret_encrypted = None;

        assert!(!provider_has_oauth_config(&provider));
    }

    #[test]
    fn telegram_widget_is_connectable_when_bot_is_configured() {
        let mut provider = make_provider("telegram_widget");
        provider.client_id_param_name = Some("NyxIdBot".to_string());

        assert!(provider_has_oauth_config(&provider));
    }

    #[test]
    fn telegram_widget_with_invalid_bot_username_is_not_connectable() {
        let mut provider = make_provider("telegram_widget");
        provider.client_id_param_name = Some("not-a-bot".to_string());

        assert!(!provider_has_oauth_config(&provider));
    }

    #[test]
    fn update_revocation_distinguishes_omitted_null_and_object() {
        let omitted: UpdateProviderRequest = serde_json::from_value(serde_json::json!({}))
            .expect("omitted revocation should deserialize");
        assert!(omitted.revocation.is_none());

        let cleared: UpdateProviderRequest =
            serde_json::from_value(serde_json::json!({ "revocation": null }))
                .expect("null revocation should deserialize");
        assert!(matches!(cleared.revocation, Some(None)));

        let configured: UpdateProviderRequest = serde_json::from_value(serde_json::json!({
            "revocation": {
                "style": "github",
                "url": "https://api.github.com/applications",
                "auth": "inherit",
                "revokes_grant": true
            }
        }))
        .expect("structured revocation should deserialize");
        let configured = configured
            .revocation
            .flatten()
            .expect("structured revocation should be present");
        assert_eq!(configured.style, "github");
        assert_eq!(configured.request_encoding, "form");
        assert!(configured.revokes_grant);
    }

    #[test]
    fn provider_response_exposes_dedicated_revocation_shape() {
        let mut provider = make_provider("oauth2");
        provider.revocation = Some(RevocationConfig {
            effect_scope: None,
            request_encoding: "form".to_string(),
            style: "github".to_string(),
            url: "https://api.github.com/applications".to_string(),
            auth: "inherit".to_string(),
            revokes_grant: true,
        });

        let response = serde_json::to_value(provider_to_response(provider))
            .expect("provider response should serialize");
        assert_eq!(
            response.get("revocation"),
            Some(&serde_json::json!({
                "request_encoding": "form",
                "style": "github",
                "url": "https://api.github.com/applications",
                "auth": "inherit",
                "effect_scope": null,
                "revokes_grant": true
            }))
        );
    }

    #[test]
    fn provider_response_lifts_legacy_revocation_alias() {
        let mut provider = make_provider("oauth2");
        provider.revocation_url = Some("https://example.com/revoke".to_string());

        let response = serde_json::to_value(provider_to_response(provider))
            .expect("provider response should serialize");
        assert_eq!(
            response.get("revocation"),
            Some(&serde_json::json!({
                "request_encoding": "form",
                "style": "rfc7009",
                "url": "https://example.com/revoke",
                "auth": "inherit",
                "effect_scope": null,
                "revokes_grant": false
            }))
        );
    }
}
