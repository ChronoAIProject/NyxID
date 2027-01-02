use axum::{
    Json,
    extract::{FromRequestParts, Path, Request, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use zeroize::Zeroizing;
// axum-extra's Form/Query decode repeated keys (`resource=a&resource=b`,
// `allowed_service_ids=...`) into Vec fields via serde_html_form; axum's
// built-in serde_urlencoded extractors reject them (#1115).
use axum_extra::extract::{Form, Query, QueryRejection};
use base64::Engine as _;
use chrono::{DateTime, Utc};
use jsonwebtoken::{Algorithm, Header, Validation, decode, encode};
use mongodb::bson::doc;
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::handlers::admin_helpers::extract_user_agent;
use crate::models::authorization_code::{ExternalSubjectRef, validate_external_subject_params};
use crate::mw::cookie_domain::IssuerAddress;
use crate::mw::rate_limit::AuditIp;
// Keep both import surfaces: this handler resolves consent-scoped resources and
// service-account principals in the OAuth endpoints.
use crate::models::consent::{Consent, IncrementalConsent, ServiceAccessMode};
use crate::models::service_account::{COLLECTION_NAME as SERVICE_ACCOUNTS, ServiceAccount};
use crate::models::user::{COLLECTION_NAME as USERS, User};
use crate::models::user_service::UserService;
// USER_SERVICES collection const is only referenced from the #[cfg(test)] module
// now that production consent resolution goes through user_service_service.
#[cfg(test)]
use crate::models::user_service::COLLECTION_NAME as USER_SERVICES;
use crate::mw::auth::{AuthMethod, AuthUser, OptionalAuthUser};
use crate::services::{
    audit_service, browser_sso_provider, consent_service, incremental_consent_service,
    oauth_broker_service, oauth_client_service, oauth_consent_request_service,
    oauth_resource_service, oauth_service, par_service, service_account_service,
    social_token_exchange_service, token_exchange_service, user_service_service,
};
use crate::telemetry::{TelemetryContext, TelemetryEvent, emit_event, hash_short_id};

// --- Request / Response types ---

#[derive(Clone, Deserialize)]
pub struct AuthorizeQuery {
    #[serde(default)]
    pub response_type: String,
    pub client_id: String,
    #[serde(default)]
    pub redirect_uri: String,
    pub scope: Option<String>,
    pub state: Option<String>,
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<String>,
    pub nonce: Option<String>,
    pub external_subject_platform: Option<String>,
    pub external_subject_tenant: Option<String>,
    pub external_subject_external_user_id: Option<String>,
    /// SHA-256 identifier of an existing broker binding whose service grant
    /// the authenticated owner is reviewing. The raw binding credential is
    /// never sent through the browser.
    pub binding_grant_id: Option<String>,
    /// OIDC prompt parameter: "none", "login", "consent", or space-separated combo.
    pub prompt: Option<String>,
    pub request_uri: Option<String>,
    #[serde(default)]
    pub resource: Vec<String>,
    #[serde(default)]
    pub service_access_mode: Option<ServiceAccessMode>,
    #[serde(default)]
    pub include_granted_scopes: bool,
    #[serde(default)]
    pub requested_service_ids: Vec<String>,
    #[serde(skip)]
    pub incremental_consent: Option<IncrementalConsent>,
    #[serde(skip)]
    pub machine_approval_request_id: Option<String>,
    #[serde(skip)]
    pub consent_request_iat: Option<i64>,
    #[serde(skip)]
    pub consent_request_fence: Option<String>,
}

#[derive(Deserialize)]
pub struct ConsentDecisionForm {
    pub response_type: String,
    pub client_id: String,
    pub redirect_uri: String,
    pub scope: Option<String>,
    pub state: Option<String>,
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<String>,
    pub nonce: Option<String>,
    pub external_subject_platform: Option<String>,
    pub external_subject_tenant: Option<String>,
    pub external_subject_external_user_id: Option<String>,
    pub binding_grant_id: Option<String>,
    pub prompt: Option<String>,
    #[serde(default = "default_allow_all_services_form")]
    pub allow_all_services: bool,
    #[serde(default)]
    pub allowed_service_ids: Vec<String>,
    pub consent_request: Option<String>,
    #[serde(default)]
    pub resource: Vec<String>,
    pub decision: String,
    #[serde(default)]
    pub service_access_mode: Option<ServiceAccessMode>,
    #[serde(default)]
    pub requested_service_ids: Vec<String>,
    /// Older consent pages submitted controls the server never enforced.
    #[serde(default)]
    pub write_access: Option<String>,
    /// Deterministic browser-document signal supplied by the consent form.
    /// Fetch Metadata is retained as an additional signal for newer browsers.
    #[serde(default)]
    pub browser_form: bool,
}

fn validate_consent_write_access(write_access: Option<&str>) -> AppResult<()> {
    match write_access {
        None | Some("all") => Ok(()),
        _ => Err(AppError::BadRequest(
            "Read-only service access is not supported. Reload the consent page to review the supported permissions.".to_string(),
        )),
    }
}

fn default_allow_all_services_form() -> bool {
    false
}

#[derive(Serialize)]
pub struct AuthorizeResponse {
    pub redirect_url: String,
}

#[derive(Deserialize)]
pub struct TokenRequest {
    pub grant_type: String,
    pub code: Option<Zeroizing<String>>,
    pub redirect_uri: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<Zeroizing<String>>,
    pub code_verifier: Option<Zeroizing<String>>,
    pub refresh_token: Option<Zeroizing<String>>,
    /// RFC 8693 Token Exchange: the user's access token
    pub subject_token: Option<Zeroizing<String>>,
    /// RFC 8693 Token Exchange: must be "urn:ietf:params:oauth:token-type:access_token"
    pub subject_token_type: Option<String>,
    /// Requested scope (used by token exchange)
    pub scope: Option<String>,
    /// Explicit service authority requested for `mcp:catalog:read`.
    #[serde(default)]
    pub allowed_service_ids: Vec<String>,
    /// `true` requests no additional service narrowing.
    pub allow_all_services: Option<bool>,
    /// Explicit node authority requested for `mcp:catalog:read`.
    #[serde(default)]
    pub allowed_node_ids: Vec<String>,
    /// `true` requests no additional node narrowing.
    pub allow_all_nodes: Option<bool>,
    /// Social provider hint for external token exchange ("google" or "github")
    pub provider: Option<String>,
    #[serde(default)]
    pub resource: Vec<String>,
}

#[derive(Serialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub token_type: String,
    pub expires_in: i64,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding_updated: Option<bool>,
    /// RFC 8693: Indicates the type of the issued token (only for token exchange grant).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issued_token_type: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct UserinfoResponse {
    pub sub: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email_verified: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picture: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roles: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub org_memberships: Option<Vec<UserinfoMembership>>,
}

#[derive(Debug, Serialize)]
pub struct UserinfoMembership {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    org_id: String,
    role: &'static str,
}

// --- Introspection / Revocation types ---

#[derive(Deserialize)]
pub struct IntrospectRequest {
    pub token: Zeroizing<String>,
    pub token_type_hint: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<Zeroizing<String>>,
    /// Catalog service whose registered confidential client verifies an agent key.
    pub service_id: Option<String>,
    #[serde(flatten)]
    pub resource_request: crate::services::resource_request_proof::IntrospectionInput,
}

#[derive(Debug, Serialize)]
pub struct IntrospectResponse {
    #[serde(flatten)]
    pub principal: Option<Box<crate::services::identity_service::PrincipalClaims>>,
    pub active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aud: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exp: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iat: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iss: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jti: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roles: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource: Option<Vec<String>>,
}

#[derive(Deserialize)]
pub struct RevokeRequest {
    pub token: Zeroizing<String>,
    pub token_type_hint: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<Zeroizing<String>>,
}

#[derive(Deserialize)]
pub struct GetBindingQuery {
    pub client_id: Option<String>,
    pub client_secret: Option<Zeroizing<String>>,
}

#[derive(Serialize)]
pub struct GetBindingResponse {
    pub binding_id: String,
    pub client_id: String,
    pub nyx_subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_subject_ref: Option<crate::models::authorization_code::ExternalSubjectRef>,
    pub scopes: Vec<String>,
    pub created_at: String,
    pub last_used_at: Option<String>,
    pub revoked: bool,
}

#[derive(Deserialize)]
pub struct ListBindingsByExternalSubjectQuery {
    pub client_id: Option<String>,
    pub client_secret: Option<Zeroizing<String>>,
    pub external_subject_platform: Option<String>,
    pub external_subject_tenant: Option<String>,
    pub external_subject_external_user_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct BindingSummary {
    pub binding_hash: String,
    pub client_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_subject_ref: Option<crate::models::authorization_code::ExternalSubjectRef>,
    pub scopes: Vec<String>,
    pub created_at: String,
    pub last_used_at: Option<String>,
    pub revoked: bool,
}

#[derive(Debug, Serialize)]
pub struct ListBindingsResponse {
    pub bindings: Vec<BindingSummary>,
}

#[derive(Deserialize)]
pub struct PushedAuthorizationRequestForm {
    pub response_type: String,
    pub client_id: Option<String>,
    pub client_secret: Option<Zeroizing<String>>,
    pub redirect_uri: String,
    pub scope: Option<String>,
    pub state: Option<String>,
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<String>,
    pub nonce: Option<String>,
    pub prompt: Option<String>,
    #[serde(default)]
    pub resource: Vec<String>,
    pub external_subject_platform: Option<String>,
    pub external_subject_tenant: Option<String>,
    pub external_subject_external_user_id: Option<String>,
    pub binding_grant_id: Option<String>,
    #[serde(default)]
    pub service_access_mode: Option<ServiceAccessMode>,
    #[serde(default)]
    pub include_granted_scopes: bool,
    #[serde(default)]
    pub requested_service_ids: Vec<String>,
}

#[derive(Serialize)]
pub struct PushedAuthorizationRequestResponse {
    pub request_uri: String,
    pub expires_in: i64,
}

// --- RFC 6749 §5.2 OAuth Error Response ---

/// RFC 6749 §5.2 compliant error body for the token endpoint.
/// Standard OAuth clients expect `error` + `error_description`, not our
/// internal `ErrorResponse` format which carries `error_code` / `message`.
#[derive(Serialize)]
struct OAuthErrorBody {
    error: &'static str,
    error_description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_code: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_token: Option<zeroize::Zeroizing<String>>,
}
crate::errors::redacted_debug!(OAuthErrorBody);

const CONSENT_REQUEST_AUDIENCE: &str = "nyxid/oauth-consent";
const CONSENT_REQUEST_TOKEN_TYPE: &str = "oauth_consent_request";
const CONSENT_REQUEST_TTL_SECS: i64 = 15 * 60;

#[derive(Debug, Serialize, Deserialize)]
struct ConsentRequestClaims {
    sub: String,
    iss: String,
    aud: String,
    exp: i64,
    iat: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    consent_request_fence: Option<String>,
    token_type: String,
    response_type: String,
    client_id: String,
    redirect_uri: String,
    scope: Option<String>,
    state: Option<String>,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    nonce: Option<String>,
    external_subject_platform: Option<String>,
    external_subject_tenant: Option<String>,
    external_subject_external_user_id: Option<String>,
    binding_grant_id: Option<String>,
    prompt: Option<String>,
    resource: Vec<String>,
    #[serde(default)]
    service_access_mode: Option<ServiceAccessMode>,
    #[serde(default)]
    requested_service_ids: Vec<String>,
    #[serde(default)]
    incremental_consent: Option<IncrementalConsent>,
    #[serde(default)]
    machine_approval_request_id: Option<String>,
}

/// Map internal `AppError` to an RFC 6749 §5.2 JSON error response.
/// Uses `AppError::oauth_error_code()` and `AppError::oauth_status()` —
/// each variant declares its own OAuth semantics, no string matching.
fn oauth_error_response(err: AppError) -> Response {
    let status = err.oauth_status();
    let oauth_error = err.oauth_error_code();

    let description = match &err {
        AppError::Internal(_) | AppError::DatabaseError(_) => {
            "An internal error occurred".to_string()
        }
        other => other.to_string(),
    };

    let mut response = (
        status,
        axum::Json(OAuthErrorBody {
            error: oauth_error,
            error_description: description,
            error_code: matches!(
                err,
                AppError::MfaRequired { .. } | AppError::OAuthAuthorityUnavailable
            )
            .then_some(err.error_code()),
            session_token: match &err {
                AppError::MfaRequired { session_token } => {
                    Some(zeroize::Zeroizing::new(session_token.clone()))
                }
                _ => None,
            },
        }),
    )
        .into_response();
    if matches!(err, AppError::OAuthAuthorityUnavailable) {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, "1".parse().expect("fixed Retry-After"));
    }
    response
}

fn parse_basic_client_credentials(
    headers: &HeaderMap,
) -> AppResult<Option<(String, Zeroizing<String>)>> {
    let Some(value) = headers.get(header::AUTHORIZATION) else {
        return Ok(None);
    };
    let raw = value
        .to_str()
        .map_err(|_| AppError::Unauthorized("Invalid client credentials".to_string()))?;
    let Some(encoded) = raw
        .strip_prefix("Basic ")
        .or_else(|| raw.strip_prefix("basic "))
    else {
        return Ok(None);
    };

    let mut decoded = Zeroizing::new(Vec::new());
    base64::engine::general_purpose::STANDARD
        .decode_vec(encoded.trim(), &mut decoded)
        .map_err(|_| AppError::Unauthorized("Invalid client credentials".to_string()))?;
    let decoded = std::str::from_utf8(&decoded)
        .map_err(|_| AppError::Unauthorized("Invalid client credentials".to_string()))?;
    let (client_id, client_secret) = decoded
        .split_once(':')
        .ok_or_else(|| AppError::Unauthorized("Invalid client credentials".to_string()))?;

    let client_id = urlencoding::decode(client_id)
        .map_err(|_| AppError::Unauthorized("Invalid client credentials".to_string()))?
        .into_owned();
    let client_secret = match urlencoding::decode_binary(client_secret.as_bytes()) {
        std::borrow::Cow::Borrowed(_) => Zeroizing::new(client_secret.to_owned()),
        std::borrow::Cow::Owned(bytes) => crate::crypto::guarded_utf8(Zeroizing::new(bytes))
            .map_err(|_| AppError::Unauthorized("Invalid client credentials".to_string()))?,
    };

    Ok(Some((client_id, client_secret)))
}

fn client_credentials_from_basic_or_params(
    basic: Option<(String, Zeroizing<String>)>,
    client_id: Option<String>,
    client_secret: Option<Zeroizing<String>>,
) -> Option<(String, Option<Zeroizing<String>>)> {
    match (basic, client_id, client_secret) {
        (Some((id, _)), Some(query_id), _) if query_id != id => None,
        (Some((id, secret)), _, _) => Some((id, Some(secret))),
        (None, Some(id), secret) => Some((id, secret)),
        _ => None,
    }
}

fn non_empty_resources(resources: &[String]) -> Option<&[String]> {
    (!resources.is_empty()).then_some(resources)
}

fn response_resources(resources: Vec<String>) -> Option<Vec<String>> {
    (!resources.is_empty()).then_some(resources)
}

fn dpop_token_error(err: AppError) -> AppError {
    match err {
        AppError::Unauthorized(message) => AppError::InvalidDpopProof(message),
        other => other,
    }
}

async fn sender_constraint_from_headers(
    state: &AppState,
    headers: &HeaderMap,
) -> AppResult<Option<crate::crypto::jwt::Cnf>> {
    let dpop_jkt = match headers.get("dpop") {
        Some(value) => {
            let proof = value
                .to_str()
                .map_err(|_| AppError::InvalidDpopProof("invalid DPoP proof".to_string()))?;
            Some(
                crate::crypto::dpop::validate_configured_proof(
                    proof,
                    "POST",
                    "/oauth/token",
                    &state.config,
                    &state.db,
                )
                .await
                .map_err(dpop_token_error)?,
            )
        }
        None => None,
    };

    let mtls_header_name = state
        .config
        .mtls_client_cert_header
        .as_deref()
        .filter(|header| !header.trim().is_empty());
    let mtls_x5t_s256 = match (dpop_jkt.as_ref(), mtls_header_name) {
        (Some(_), Some(header_name)) => {
            if headers.get(header_name).is_some() {
                tracing::debug!(
                    "DPoP and mTLS client certificate headers both present; using DPoP binding"
                );
            }
            None
        }
        (None, Some(header_name)) => match headers.get(header_name) {
            Some(value) => {
                let cert = value.to_str().map_err(|_| {
                    AppError::Unauthorized("invalid mTLS client certificate header".to_string())
                })?;
                if cert.trim().is_empty() {
                    None
                } else {
                    Some(crate::crypto::mtls::cert_thumbprint_from_header(cert)?)
                }
            }
            None => None,
        },
        (_, None) => None,
    };

    Ok(oauth_broker_service::sender_constraint_from_proofs(
        dpop_jkt.as_deref(),
        mtls_x5t_s256.as_deref(),
    ))
}

fn intersect_service_ids(left: &[String], right: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for id in left {
        if right.iter().any(|granted| granted == id) && !out.iter().any(|existing| existing == id) {
            out.push(id.clone());
        }
    }
    out
}

async fn consent_requires_prompt(
    db: &mongodb::Database,
    client: &crate::models::oauth_client::OauthClient,
    redirect_uri: &str,
    consent: Option<&Consent>,
    resolved_resources: Option<&oauth_resource_service::ResolvedOAuthResources>,
) -> AppResult<bool> {
    let Some(grant) = consent else {
        return Ok(true);
    };
    if !grant.allow_all_services {
        let Some(allowed) = grant.allowed_service_ids.as_ref() else {
            return Ok(true);
        };
        if resolved_resources
            .is_some_and(|resources| resources.service_ids.iter().any(|id| !allowed.contains(id)))
        {
            return Ok(true);
        }
    }
    oauth_service::reviewed_redirect_requires_prompt(db, client, redirect_uri, grant).await
}

async fn resolve_binding_grant_review(
    state: &AppState,
    params: &AuthorizeQuery,
    user_id: &str,
    external_subject: Option<&ExternalSubjectRef>,
) -> AppResult<Option<oauth_broker_service::BindingGrantSnapshot>> {
    let Some(binding_hash) = params.binding_grant_id.as_deref() else {
        return Ok(None);
    };
    if params.service_access_mode.is_some() {
        return oauth_broker_service::resolve_binding_grant_for_subject(
            &state.db,
            &params.client_id,
            user_id,
            external_subject,
            binding_hash,
        )
        .await
        .map(Some);
    }
    let external_subject = external_subject.ok_or_else(|| {
        AppError::InvalidTarget("binding grant review requires an external subject".to_string())
    })?;

    oauth_broker_service::resolve_binding_grant(
        &state.db,
        &params.client_id,
        user_id,
        external_subject,
        binding_hash,
    )
    .await
    .map(Some)
}

fn params_from_consent_form(form: &ConsentDecisionForm) -> AuthorizeQuery {
    AuthorizeQuery {
        response_type: form.response_type.clone(),
        client_id: form.client_id.clone(),
        redirect_uri: form.redirect_uri.clone(),
        scope: form.scope.clone(),
        state: form.state.clone(),
        code_challenge: form.code_challenge.clone(),
        code_challenge_method: form.code_challenge_method.clone(),
        nonce: form.nonce.clone(),
        external_subject_platform: form.external_subject_platform.clone(),
        external_subject_tenant: form.external_subject_tenant.clone(),
        external_subject_external_user_id: form.external_subject_external_user_id.clone(),
        binding_grant_id: form.binding_grant_id.clone(),
        service_access_mode: form.service_access_mode,
        include_granted_scopes: form.service_access_mode.is_some(),
        requested_service_ids: form.requested_service_ids.clone(),
        incremental_consent: None,
        machine_approval_request_id: None,
        consent_request_iat: None,
        consent_request_fence: None,
        prompt: form.prompt.clone(),
        resource: form.resource.clone(),
        request_uri: None,
    }
}

fn selected_resources_are_subset(requested: &[String], selected: &[String]) -> bool {
    selected
        .iter()
        .all(|resource| requested.iter().any(|allowed| allowed == resource))
}

fn sign_consent_request(
    state: &AppState,
    user_id: &str,
    params: &AuthorizeQuery,
    validated_scope: &str,
) -> AppResult<String> {
    let now = Utc::now().timestamp();
    let claims = ConsentRequestClaims {
        sub: user_id.to_string(),
        iss: state.config.jwt_issuer.clone(),
        aud: CONSENT_REQUEST_AUDIENCE.to_string(),
        exp: now + CONSENT_REQUEST_TTL_SECS,
        iat: now,
        consent_request_fence: params.consent_request_fence.clone(),
        token_type: CONSENT_REQUEST_TOKEN_TYPE.to_string(),
        response_type: params.response_type.clone(),
        client_id: params.client_id.clone(),
        redirect_uri: params.redirect_uri.clone(),
        scope: Some(
            params
                .incremental_consent
                .as_ref()
                .map(|s| s.scopes.as_str())
                .unwrap_or(validated_scope)
                .to_string(),
        ),
        state: params.state.clone(),
        code_challenge: params.code_challenge.clone(),
        code_challenge_method: params.code_challenge_method.clone(),
        nonce: params.nonce.clone(),
        external_subject_platform: params.external_subject_platform.clone(),
        external_subject_tenant: params.external_subject_tenant.clone(),
        external_subject_external_user_id: params.external_subject_external_user_id.clone(),
        binding_grant_id: params.binding_grant_id.clone(),
        service_access_mode: params.service_access_mode,
        requested_service_ids: params.requested_service_ids.clone(),
        incremental_consent: params.incremental_consent.clone(),
        machine_approval_request_id: params.machine_approval_request_id.clone(),
        prompt: params.prompt.clone(),
        resource: params.resource.clone(),
    };

    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(state.jwt_keys.kid.clone());

    encode(&header, &claims, &state.jwt_keys.encoding)
        .map_err(|e| AppError::Internal(format!("Failed to encode consent request: {e}")))
}

fn verify_consent_request(
    state: &AppState,
    token: &str,
    user_id: &str,
) -> AppResult<AuthorizeQuery> {
    verify_consent_request_with_expiry(state, token, user_id, false)
}

fn verify_consent_request_with_expiry(
    state: &AppState,
    token: &str,
    user_id: &str,
    allow_expired: bool,
) -> AppResult<AuthorizeQuery> {
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&state.config.accepted_jwt_issuers());
    validation.set_audience(&[CONSENT_REQUEST_AUDIENCE]);
    validation.validate_exp = !allow_expired;

    let claims = decode::<ConsentRequestClaims>(
        token,
        state
            .jwt_keys
            .decoding_key(token)
            .map_err(|_| AppError::BadRequest("Invalid consent request".into()))?,
        &validation,
    )
    .map_err(|error| match error.kind() {
        jsonwebtoken::errors::ErrorKind::ExpiredSignature => consent_service::grant_changed(),
        _ => AppError::BadRequest("Invalid consent request".to_string()),
    })?
    .claims;

    if claims.token_type != CONSENT_REQUEST_TOKEN_TYPE
        || claims.sub != user_id
        || (allow_expired && claims.exp < Utc::now().timestamp() - 24 * 60 * 60)
    {
        return Err(AppError::BadRequest("Invalid consent request".to_string()));
    }

    Ok(AuthorizeQuery {
        response_type: claims.response_type,
        client_id: claims.client_id,
        redirect_uri: claims.redirect_uri,
        scope: claims.scope,
        state: claims.state,
        code_challenge: claims.code_challenge,
        code_challenge_method: claims.code_challenge_method,
        nonce: claims.nonce,
        external_subject_platform: claims.external_subject_platform,
        external_subject_tenant: claims.external_subject_tenant,
        external_subject_external_user_id: claims.external_subject_external_user_id,
        binding_grant_id: claims.binding_grant_id,
        service_access_mode: claims.service_access_mode,
        include_granted_scopes: claims.service_access_mode.is_some(),
        requested_service_ids: claims.requested_service_ids,
        incremental_consent: claims.incremental_consent,
        machine_approval_request_id: claims.machine_approval_request_id,
        consent_request_iat: Some(claims.iat),
        consent_request_fence: claims.consent_request_fence,
        prompt: claims.prompt,
        resource: claims.resource,
        request_uri: None,
    })
}

// --- Handlers ---

/// GET /oauth/authorize
///
/// OAuth 2.0 Authorization Endpoint (dual-mode).
///
/// **Browser mode** (Accept: text/html, default): Used by MCP clients that open
/// a browser. Unauthenticated requests are 302-redirected to the frontend login
/// page with a `return_to` parameter. Authenticated requests receive a 302
/// redirect to the client's `redirect_uri` with the authorization code.
///
/// **API mode** (Accept: application/json): Used by the frontend SPA.
/// Requires a pre-authenticated session/token. Returns a JSON body with the
/// redirect URL. This preserves backward compatibility.
///
/// Requires PKCE (code_challenge) for all requests. Only S256 method is supported.
pub async fn authorize(
    State(state): State<AppState>,
    opt_auth: OptionalAuthUser,
    headers: HeaderMap,
    query_result: Result<Query<AuthorizeQuery>, QueryRejection>,
) -> Result<Response, AppError> {
    let is_browser_mode = !accepts_json(&headers);

    let params = match query_result {
        Ok(Query(p)) => p,
        Err(_) => {
            return authorize_query_rejected(&state.config.frontend_url, is_browser_mode);
        }
    };

    crate::services::assistant_workspaces::ordinary_client(&params.client_id)?;
    if browser_sso_provider::is_configured(&state.config, &params.client_id) {
        return authorize_browser_sso(&state, opt_auth, &params, is_browser_mode).await;
    }

    if let Some(request_uri) = params.request_uri.as_deref()
        && opt_auth.0.is_none()
    {
        if is_browser_mode {
            if state.config.browser_sso.isolated_cookies
                && let Some(record) =
                    par_service::inspect_request(&state.db, request_uri, &params.client_id).await?
                && parse_prompt(record.prompt.as_deref()).contains("none")
            {
                let params = resolve_pushed_authorize_params(&state, params).await?;
                return authorize_inner(&state, opt_auth, &params, true, None).await;
            }
            let return_to = build_authorize_url(&state.config.frontend_url, &params);
            let login_url = format!(
                "{}/login?return_to={}",
                state.config.frontend_url.trim_end_matches('/'),
                urlencoding::encode(&return_to),
            );
            return Ok(redirect_302(&login_url));
        }
        return Err(AppError::Unauthorized(
            "Authentication required".to_string(),
        ));
    }

    let params = match resolve_pushed_authorize_params(&state, params).await {
        Ok(params) => params,
        Err(err) if is_browser_mode => {
            let error_url =
                build_frontend_authorization_error_url(&state.config.frontend_url, &err);
            return Ok(redirect_302(&error_url));
        }
        Err(err) => return Err(err),
    };

    let external_subject = validate_external_subject_params(
        params.external_subject_platform.as_deref(),
        params.external_subject_tenant.as_deref(),
        params.external_subject_external_user_id.as_deref(),
    );

    let is_authenticated = opt_auth.0.is_some();
    tracing::info!(
        client_id = %params.client_id,
        is_browser_mode,
        is_authenticated,
        "OAuth authorize endpoint hit"
    );

    let result = match external_subject {
        Ok(external_subject) => {
            authorize_inner(
                &state,
                opt_auth,
                &params,
                is_browser_mode,
                external_subject.as_ref(),
            )
            .await
        }
        Err(err) => Err(err),
    };

    match result {
        Ok(response) => Ok(response),
        Err(ref err) if is_browser_mode => {
            tracing::warn!(
                client_id = %params.client_id,
                reason = err.error_key(),
                "OAuth authorize failed, redirecting to error page"
            );
            if (params.service_access_mode.is_some() || params.include_granted_scopes)
                && oauth_service::validate_client(
                    &state.db,
                    &params.client_id,
                    &params.redirect_uri,
                )
                .await
                .is_ok()
            {
                return Ok(incremental_authorize_error_callback(&params, err));
            }
            let error_url = build_frontend_authorization_error_url(&state.config.frontend_url, err);
            Ok(redirect_302(&error_url))
        }
        Err(err) => Err(err),
    }
}

fn restricted_authorize_shape(params: &AuthorizeQuery) -> bool {
    params.response_type == "code"
        && params.scope.as_deref() == Some("openid")
        && params.code_challenge_method.as_deref() == Some("S256")
        && params.code_challenge.as_deref().is_some_and(|challenge| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(challenge)
                .is_ok_and(|bytes| bytes.len() == 32)
        })
        && [params.nonce.as_deref(), params.state.as_deref()]
            .into_iter()
            .all(|value| {
                value.is_some_and(|value| {
                    (16..=256).contains(&value.len())
                        && value
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte))
                })
            })
        && params.request_uri.is_none()
        && params.resource.is_empty()
        && params.binding_grant_id.is_none()
        && params.external_subject_platform.is_none()
        && params.external_subject_tenant.is_none()
        && params.external_subject_external_user_id.is_none()
        && params.service_access_mode.is_none()
        && !params.include_granted_scopes
        && params.requested_service_ids.is_empty()
}

async fn authorize_browser_sso(
    state: &AppState,
    auth: OptionalAuthUser,
    params: &AuthorizeQuery,
    browser: bool,
) -> AppResult<Response> {
    let client =
        browser_sso_provider::registration(&state.db, &state.config, &params.client_id).await?;
    if client.redirect_uri != params.redirect_uri {
        return Err(AppError::InvalidRedirectUri);
    }
    let prompts = parse_prompt(params.prompt.as_deref());
    let silent = prompts.contains("none");
    if !browser
        || !restricted_authorize_shape(params)
        || prompts
            .iter()
            .any(|prompt| !matches!(*prompt, "none" | "consent"))
        || (silent && prompts.len() > 1)
    {
        return Ok(redirect_302(&build_callback_error_url(
            params,
            "invalid_request",
            "The browser SSO request or prompt is unsupported",
        )));
    }
    let signed_in = auth
        .0
        .filter(|auth| auth.auth_method == AuthMethod::Session);
    let Some(auth) = signed_in else {
        if silent {
            return Ok(redirect_302(&build_callback_error_url(
                params,
                "login_required",
                "Sign in required",
            )));
        }
        let mut return_params = params.clone();
        return_params.prompt = prompts.contains("consent").then(|| "consent".into());
        let return_to = build_authorize_url(&state.config.frontend_url, &return_params);
        return Ok(redirect_302(&format!(
            "{}/login?return_to={}",
            state.config.frontend_url.trim_end_matches('/'),
            urlencoding::encode(&return_to)
        )));
    };
    let user_id = auth.user_id.to_string();
    let consent =
        consent_service::check_consent(&state.db, &user_id, &params.client_id, "openid").await?;
    if consent.is_none() || prompts.contains("consent") {
        if silent {
            return Ok(redirect_302(&build_callback_error_url(
                params,
                "consent_required",
                "Consent required",
            )));
        }
        let url = build_review_consent_url(
            state,
            &user_id,
            params,
            browser_sso_provider::DISPLAY_NAME,
            "openid",
            &AppDefaultServiceHints::default(),
        )
        .await?;
        return Ok(redirect_302(&url));
    }
    let reference = consent_service::ensure_issuance_reference(
        &state.db,
        consent.as_ref().ok_or_else(browser_sso_provider::denied)?,
    )
    .await?;
    browser_sso_code_response(state, &auth, params, &client, &reference).await
}

async fn browser_sso_code_response(
    state: &AppState,
    auth: &AuthUser,
    params: &AuthorizeQuery,
    client: &browser_sso_provider::Registration,
    consent: &crate::models::consent::ProtectedConsentRef,
) -> AppResult<Response> {
    let code = browser_sso_provider::issue_code(
        state,
        client,
        auth,
        params
            .code_challenge
            .as_deref()
            .ok_or_else(browser_sso_provider::denied)?,
        params
            .nonce
            .as_deref()
            .ok_or_else(browser_sso_provider::denied)?,
        consent,
    )
    .await?;
    Ok(redirect_302(&build_callback_url(params, &code)))
}

/// POST /oauth/authorize/decision
///
/// Browser consent decision endpoint. Accepts allow/deny from the consent page
/// and either issues an authorization code or redirects with access_denied.
pub async fn authorize_incremental_decision(
    State(state): State<AppState>,
    opt_auth: OptionalAuthUser,
    tele: TelemetryContext,
    Form(form): Form<ConsentDecisionForm>,
) -> Result<Response, AppError> {
    if form.service_access_mode != Some(ServiceAccessMode::Incremental) {
        return Err(AppError::BadRequest(
            "Incremental consent required".to_string(),
        ));
    }
    let review_user = opt_auth.0.as_ref().map(|user| user.user_id.to_string());
    let signed_request = form.consent_request.clone();
    let browser_form = form.browser_form;
    match authorize_decision(State(state.clone()), opt_auth, tele, Form(form)).await {
        Ok(response) => Ok(response),
        Err(error) => {
            if let (Some(user_id), Some(signed_request)) = (review_user, signed_request)
                && let Ok(params) =
                    verify_consent_request_with_expiry(&state, &signed_request, &user_id, true)
                && params.service_access_mode.is_some()
                && oauth_service::validate_client(
                    &state.db,
                    &params.client_id,
                    &params.redirect_uri,
                )
                .await
                .is_ok()
            {
                let response = incremental_error_callback(&params, &error);
                return Ok(if browser_form {
                    crate::handlers::oauth_consent_response::mark_browser_form_response(response)
                } else {
                    response
                });
            }
            Err(error)
        }
    }
}

#[derive(Serialize)]
pub struct ConsentRequestResponse {
    token: String,
}

pub async fn get_consent_request(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(handle): Path<String>,
) -> AppResult<Json<ConsentRequestResponse>> {
    if !matches!(
        auth_user.auth_method,
        AuthMethod::Session | AuthMethod::AccessToken
    ) {
        return Err(AppError::Forbidden(
            "Browser authentication required".to_string(),
        ));
    }
    let token =
        oauth_consent_request_service::get(&state.db, &auth_user.user_id.to_string(), &handle)
            .await?;
    Ok(Json(ConsentRequestResponse { token }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareMachineConsentRequest {
    pub consent_request: String,
    pub selection: crate::services::machine_external_grant_service::GrantSelection,
}

/// Human-only stage of the existing consent page. Route registration is deferred
/// until the full external Machine authority protocol is integrated.
pub async fn prepare_machine_consent(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(body): Json<PrepareMachineConsentRequest>,
) -> AppResult<Json<ConsentRequestResponse>> {
    super::login_client_context::require_first_party_human(&auth)?;
    let owner = auth.user_id.to_string();
    let mut params = verify_consent_request(&state, &body.consent_request, &owner)?;
    let (_, scope) = validate_authorize_request(&state, &params).await?;
    if !scope.split_whitespace().any(|s| s == "machine") {
        return Err(AppError::InvalidScope(
            "Machine consent requires machine scope".into(),
        ));
    }
    let id = uuid::Uuid::new_v4().to_string();
    params.machine_approval_request_id = Some(id.clone());
    let token = sign_consent_request(&state, &owner, &params, &scope)?;
    crate::services::machine_oauth_consent_service::prepare(
        &state.db,
        &owner,
        &params.client_id,
        &id,
        &token,
        &body.selection,
    )
    .await?;
    Ok(Json(ConsentRequestResponse { token }))
}

pub async fn authorize_decision(
    State(state): State<AppState>,
    opt_auth: OptionalAuthUser,
    tele: TelemetryContext,
    Form(form): Form<ConsentDecisionForm>,
) -> Result<Response, AppError> {
    let browser_form = form.browser_form;
    let response = authorize_decision_inner(State(state), opt_auth, tele, Form(form)).await?;
    Ok(if browser_form {
        crate::handlers::oauth_consent_response::mark_browser_form_response(response)
    } else {
        response
    })
}

async fn authorize_decision_inner(
    State(state): State<AppState>,
    opt_auth: OptionalAuthUser,
    tele: TelemetryContext,
    Form(form): Form<ConsentDecisionForm>,
) -> Result<Response, AppError> {
    let auth_user = match opt_auth.0 {
        Some(user) => user,
        None => {
            let params = params_from_consent_form(&form);
            let return_to = build_authorize_url(&state.config.frontend_url, &params);
            let login_url = format!(
                "{}/login?return_to={}",
                state.config.frontend_url.trim_end_matches('/'),
                urlencoding::encode(&return_to),
            );
            return Ok(redirect_302(&login_url));
        }
    };

    super::login_client_context::require_first_party_human(&auth_user)?;
    let user_id_str = auth_user.user_id.to_string();
    let consent_request = form
        .consent_request
        .as_deref()
        .ok_or_else(|| AppError::BadRequest("Missing consent request".to_string()))?;
    let mut params = if form.decision == "deny" && form.service_access_mode.is_some() {
        let params =
            verify_consent_request_with_expiry(&state, consent_request, &user_id_str, true)?;
        if params.service_access_mode.is_none() {
            return Err(AppError::BadRequest("Invalid consent request".to_string()));
        }
        params
    } else {
        verify_consent_request(&state, consent_request, &user_id_str)?
    };
    if browser_sso_provider::is_configured(&state.config, &params.client_id) {
        let client =
            browser_sso_provider::registration(&state.db, &state.config, &params.client_id).await?;
        if client.redirect_uri != params.redirect_uri
            || !restricted_authorize_shape(&params)
            || auth_user.auth_method != AuthMethod::Session
        {
            return Err(browser_sso_provider::denied());
        }
        if form.decision == "deny" {
            return Ok(redirect_302(&build_callback_error_url(
                &params,
                "access_denied",
                "Consent declined",
            )));
        }
        if form.decision != "allow" || !form.resource.is_empty() {
            return Err(AppError::BadRequest(
                "Invalid browser SSO consent decision".into(),
            ));
        }
        let consent = consent_service::grant_consent_union_with_machine(
            &state.db,
            &user_id_str,
            &params.client_id,
            "openid",
            false,
            Some(Vec::new()),
            None,
            params.consent_request_iat,
            params.consent_request_fence.clone(),
        )
        .await?;
        let reference = consent_service::protected_reference(&consent)?;
        return browser_sso_code_response(&state, &auth_user, &params, &client, &reference).await;
    }
    let external_subject = validate_external_subject_params(
        params.external_subject_platform.as_deref(),
        params.external_subject_tenant.as_deref(),
        params.external_subject_external_user_id.as_deref(),
    )?;

    if form.decision == "deny" {
        oauth_service::validate_client(&state.db, &params.client_id, &params.redirect_uri).await?;
        let redirect_url = build_callback_error_url(
            &params,
            "access_denied",
            "The resource owner denied the request",
        );
        return Ok(redirect_302(&redirect_url));
    }

    if form.decision != "allow" {
        return Err(AppError::BadRequest("Invalid consent decision".to_string()));
    }

    validate_consent_write_access(form.write_access.as_deref())?;

    let (client, mut validated_scope) = validate_authorize_request(&state, &params).await?;

    // Re-resolve the reviewed binding after the consent round-trip. The
    // signed consent request carries only its hash; current ownership and
    // active grant state remain authoritative in the database.
    resolve_binding_grant_review(&state, &params, &user_id_str, external_subject.as_ref()).await?;

    if !selected_resources_are_subset(&params.resource, &form.resource) {
        return Err(AppError::InvalidTarget(
            "selected resource was not in the original authorization request".to_string(),
        ));
    }

    let machine = if validated_scope.split_whitespace().any(|s| s == "machine") {
        params
            .machine_approval_request_id
            .clone()
            .map(|request_id| {
                crate::services::machine_oauth_consent_service::MachineConsentApproval {
                    request_id,
                    signed_request: consent_request.to_owned(),
                }
            })
    } else {
        None
    };
    if machine.is_none() {
        // RFC 6749 §3.3: approving the other permissions must not require a
        // Machine grant. Only the saved, signed selection can retain this scope.
        // Narrow code authority as well as the submitted consent; the ordinary
        // union still preserves grants held by other sessions of this client.
        validated_scope = without_machine_scope(&validated_scope);
        if let Some(snapshot) = params.incremental_consent.as_mut() {
            snapshot.scopes = without_machine_scope(&snapshot.scopes);
        }
    }
    let mut code_service_access: Option<(bool, Vec<String>)> = None;
    let consent = if params.service_access_mode.is_some() {
        let snapshot = params.incremental_consent.as_ref().ok_or_else(|| {
            AppError::BadRequest("Missing incremental consent snapshot".to_string())
        })?;
        oauth_service::validate_scopes(&snapshot.scopes, &client.allowed_scopes)?;
        let approved = incremental_consent_service::approve_with_machine(
            &state.db,
            &user_id_str,
            &params.client_id,
            snapshot,
            &normalize_allowed_service_ids(form.allowed_service_ids),
            form.allow_all_services,
            params.binding_grant_id.as_deref(),
            external_subject.as_ref(),
            machine.as_ref(),
        )
        .await;
        let approved = match approved {
            Ok(approved) => approved,
            Err(error) => return Ok(incremental_error_callback(&params, &error)),
        };
        let consent = incremental_consent_service::validate_current(
            &state.db,
            &user_id_str,
            &params.client_id,
            &approved,
            params.binding_grant_id.as_deref(),
            external_subject.as_ref(),
        )
        .await?;
        params.incremental_consent = Some(approved);
        consent
    } else {
        let consent_allowed_service_ids = if form.allow_all_services {
            None
        } else {
            let mut selected_service_ids = normalize_allowed_service_ids(form.allowed_service_ids);
            let required_service_ids =
                oauth_resource_service::resolve_resource_service_ids_for_user(
                    &state.db,
                    &state.config,
                    &user_id_str,
                    &params.resource,
                )
                .await?;
            for service_id in required_service_ids {
                if !selected_service_ids
                    .iter()
                    .any(|selected| selected == &service_id)
                {
                    selected_service_ids.push(service_id);
                }
            }
            validate_allowed_service_ids(&state.db, &user_id_str, &selected_service_ids).await?;
            Some(selected_service_ids)
        };
        code_service_access = Some((
            consent_allowed_service_ids.is_none(),
            consent_allowed_service_ids.clone().unwrap_or_default(),
        ));
        consent_service::grant_consent_union_with_machine(
            &state.db,
            &user_id_str,
            &params.client_id,
            &validated_scope,
            consent_allowed_service_ids.is_none(),
            consent_allowed_service_ids.or_else(|| Some(Vec::new())),
            machine.as_ref(),
            params.consent_request_iat,
            params.consent_request_fence.clone(),
        )
        .await?
    };

    if client.client_type == "public" {
        consent_service::record_reviewed_redirect(&state.db, &consent, &params.redirect_uri)
            .await?;
    }
    let code = issue_authorization_code(
        &state,
        &auth_user,
        &params,
        &validated_scope,
        &consent,
        external_subject.as_ref(),
        code_service_access,
    )
    .await?;
    let redirect_url = build_callback_url(&params, &code);

    // OAuth consent submits from multiple client types (web consent form,
    // native desktop / mobile via custom scheme, CLI via loopback). The
    // browser form POST does not carry `X-NyxID-Client`, so the
    // request-derived `tele.surface` defaults to `"backend"` which would
    // misattribute every grant. Derive surface from the redirect URI
    // instead: loopback -> CLI, non-http(s) custom scheme -> SDK/native,
    // everything else -> web UI.
    let consent_surface: &'static str = match url::Url::parse(&params.redirect_uri).ok().map(|u| {
        let scheme = u.scheme().to_string();
        let host = u.host_str().map(str::to_string);
        (scheme, host)
    }) {
        Some((scheme, _)) if scheme != "http" && scheme != "https" => "sdk",
        Some((scheme, host))
            if scheme == "http"
                && matches!(host.as_deref(), Some("127.0.0.1" | "localhost" | "[::1]")) =>
        {
            "cli"
        }
        _ => "ui",
    };
    let tele_consent = TelemetryContext {
        surface: consent_surface,
        client_version: None,
        analytics_allowed: false,
        analytics_account: None,
    };
    emit_event(
        state.telemetry.as_deref(),
        &user_id_str,
        auth_user.api_key_id.as_deref(),
        &tele_consent,
        TelemetryEvent::OauthAuthorizationGranted {
            // Raw UUID would be scrubbed to `[UUID_REDACTED]`, collapsing
            // every OAuth client onto a single bucket. Hash keeps
            // per-client analysis possible without leaking the UUID.
            client_id: hash_short_id(&params.client_id),
            grant_type: "authorization_code".to_string(),
        },
    )
    .await;
    let _ = &tele;

    if needs_success_page(&params.redirect_uri) {
        Ok(oauth_success_page(&redirect_url))
    } else {
        Ok(redirect_302(&redirect_url))
    }
}

fn without_machine_scope(scope: &str) -> String {
    scope
        .split_whitespace()
        .filter(|scope| *scope != "machine")
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parse the `prompt` parameter into a set of prompt values (OIDC Core §3.1.2.1).
fn parse_prompt(prompt: Option<&str>) -> std::collections::HashSet<&str> {
    prompt
        .map(|p| p.split_whitespace().collect())
        .unwrap_or_default()
}

async fn authorize_inner(
    state: &AppState,
    opt_auth: OptionalAuthUser,
    params: &AuthorizeQuery,
    is_browser_mode: bool,
    external_subject: Option<&ExternalSubjectRef>,
) -> Result<Response, AppError> {
    if let Some(auth) = opt_auth.0.as_ref() {
        super::login_client_context::require_first_party_human(auth)?;
    }
    let mut normalized_params = params.clone();
    if normalized_params.include_granted_scopes {
        normalized_params.service_access_mode = Some(ServiceAccessMode::Incremental);
    }
    let params = &normalized_params;
    let (client, validated_scope) = validate_authorize_request(state, params).await?;
    if !is_browser_mode && params.service_access_mode.is_some() {
        return Err(AppError::BadRequest(
            "Incremental consent requires a browser review".to_string(),
        ));
    }
    let prompts = parse_prompt(params.prompt.as_deref());

    // OIDC Core §3.1.2.1: prompt=none is incompatible with login/consent.
    if prompts.contains("none") && (prompts.contains("login") || prompts.contains("consent")) {
        return Err(AppError::BadRequest(
            "prompt=none cannot be combined with login or consent".to_string(),
        ));
    }

    let force_login = prompts.contains("login");
    let force_consent = prompts.contains("consent");
    let silent = prompts.contains("none");

    if is_browser_mode {
        // prompt=login: treat as unauthenticated to force re-login
        let effective_auth = if force_login { None } else { opt_auth.0 };

        match effective_auth {
            None => {
                // prompt=none + unauthenticated → error, not redirect
                if silent {
                    let redirect_url = build_callback_error_url(
                        params,
                        "login_required",
                        "User is not authenticated",
                    );
                    return Ok(redirect_302(&redirect_url));
                }

                let return_to = build_authorize_url(&state.config.frontend_url, params);
                let login_url = format!(
                    "{}/login?return_to={}",
                    state.config.frontend_url.trim_end_matches('/'),
                    urlencoding::encode(&return_to),
                );
                tracing::info!(
                    client_id = %params.client_id,
                    "Unauthenticated OAuth request, redirecting to login"
                );
                Ok(redirect_302(&login_url))
            }
            Some(auth_user) => {
                let user_id_str = auth_user.user_id.to_string();

                let consent = consent_service::check_consent(
                    &state.db,
                    &user_id_str,
                    &params.client_id,
                    &validated_scope,
                )
                .await?;

                let resolved_resources = oauth_resource_service::resolve_requested_resources(
                    &state.db,
                    &state.config,
                    &user_id_str,
                    non_empty_resources(&params.resource),
                )
                .await?;
                let binding_grant =
                    resolve_binding_grant_review(state, params, &user_id_str, external_subject)
                        .await?;

                let needs_consent = crate::services::machine_oauth_consent_service::needs_review(
                    &state.db,
                    &user_id_str,
                    &params.client_id,
                    &validated_scope,
                    consent.as_ref(),
                )
                .await?
                    || params.service_access_mode.is_some()
                    || binding_grant.is_some()
                    || force_consent
                    || consent_requires_prompt(
                        &state.db,
                        &client,
                        &params.redirect_uri,
                        consent.as_ref(),
                        resolved_resources.as_ref(),
                    )
                    .await?;

                if needs_consent {
                    // prompt=none + needs consent → error, not redirect
                    if silent {
                        let redirect_url = build_callback_error_url(
                            params,
                            "consent_required",
                            "User consent is required",
                        );
                        return Ok(redirect_302(&redirect_url));
                    }

                    let mut default_service_hints =
                        review_app_default_service_hints(state, &client, &auth_user, silent)
                            .await?;
                    default_service_hints
                        .include_flow_grants(resolved_resources.as_ref(), binding_grant.as_ref());
                    let prepared = prepare_incremental_params(
                        state,
                        params,
                        &client,
                        &user_id_str,
                        resolved_resources.as_ref(),
                        binding_grant.as_ref(),
                    )
                    .await?;
                    let params = &prepared;
                    let consent_url = build_review_consent_url(
                        state,
                        &user_id_str,
                        params,
                        &client.client_name,
                        &validated_scope,
                        &default_service_hints,
                    )
                    .await?;
                    return Ok(redirect_302(&consent_url));
                }

                let consent = consent.ok_or_else(|| {
                    AppError::Internal("Consent check unexpectedly returned no grant".to_string())
                })?;

                let code = issue_authorization_code(
                    state,
                    &auth_user,
                    params,
                    &validated_scope,
                    &consent,
                    external_subject,
                    None,
                )
                .await?;
                let redirect_url = build_callback_url(params, &code);

                if needs_success_page(&params.redirect_uri) {
                    Ok(oauth_success_page(&redirect_url))
                } else {
                    Ok(redirect_302(&redirect_url))
                }
            }
        }
    } else {
        let auth_user = opt_auth
            .0
            .ok_or_else(|| AppError::Unauthorized("Authentication required".to_string()))?;

        let user_id_str = auth_user.user_id.to_string();

        let consent = consent_service::check_consent(
            &state.db,
            &user_id_str,
            &params.client_id,
            &validated_scope,
        )
        .await?;

        let resolved_resources = oauth_resource_service::resolve_requested_resources(
            &state.db,
            &state.config,
            &user_id_str,
            non_empty_resources(&params.resource),
        )
        .await?;
        let binding_grant =
            resolve_binding_grant_review(state, params, &user_id_str, external_subject).await?;

        if crate::services::machine_oauth_consent_service::needs_review(
            &state.db,
            &user_id_str,
            &params.client_id,
            &validated_scope,
            consent.as_ref(),
        )
        .await?
            || params.service_access_mode.is_some()
            || binding_grant.is_some()
            || force_consent
            || consent_requires_prompt(
                &state.db,
                &client,
                &params.redirect_uri,
                consent.as_ref(),
                resolved_resources.as_ref(),
            )
            .await?
        {
            let mut default_service_hints =
                review_app_default_service_hints(state, &client, &auth_user, silent).await?;
            default_service_hints
                .include_flow_grants(resolved_resources.as_ref(), binding_grant.as_ref());
            let prepared = prepare_incremental_params(
                state,
                params,
                &client,
                &user_id_str,
                resolved_resources.as_ref(),
                binding_grant.as_ref(),
            )
            .await?;
            let params = &prepared;
            let consent_url = build_review_consent_url(
                state,
                &user_id_str,
                params,
                &client.client_name,
                &validated_scope,
                &default_service_hints,
            )
            .await?;
            return Err(AppError::ConsentRequired { consent_url });
        }

        let consent = consent.ok_or_else(|| {
            AppError::Internal("Consent check unexpectedly returned no grant".to_string())
        })?;

        let code = issue_authorization_code(
            state,
            &auth_user,
            params,
            &validated_scope,
            &consent,
            external_subject,
            None,
        )
        .await?;
        let redirect_url = build_callback_url(params, &code);
        Ok(Json(AuthorizeResponse { redirect_url }).into_response())
    }
}

#[allow(clippy::too_many_arguments)]
async fn prepare_incremental_params(
    state: &AppState,
    params: &AuthorizeQuery,
    client: &crate::models::oauth_client::OauthClient,
    user_id: &str,
    resources: Option<&oauth_resource_service::ResolvedOAuthResources>,
    binding: Option<&oauth_broker_service::BindingGrantSnapshot>,
) -> AppResult<AuthorizeQuery> {
    let mut params = params.clone();
    if params.service_access_mode.is_some() {
        if client.created_by.as_deref() == Some("dynamic_registration") {
            let known = oauth_client_service::known_dcr_scopes(
                params.scope.as_deref().unwrap_or_default(),
            )?;
            // Incremental omission retains existing consent instead of adding
            // every registered scope. Unknown-only DCR hints behave identically.
            params.scope = (!known.is_empty()).then_some(known);
        }
        let required = incremental_consent_service::union(
            &params.requested_service_ids,
            resources
                .map(|r| r.service_ids.as_slice())
                .unwrap_or_default(),
        );
        let snapshot = incremental_consent_service::prepare(
            &state.db,
            user_id,
            &params.client_id,
            &client.client_name,
            params.scope.as_deref(),
            &required,
            &params.resource,
            binding,
        )
        .await?;
        oauth_service::validate_scopes(&snapshot.scopes, &client.allowed_scopes)?;
        params.scope = Some(snapshot.scopes.clone());
        params.incremental_consent = Some(snapshot);
    }
    Ok(params)
}

fn validate_service_access_request(
    mode: Option<ServiceAccessMode>,
    ids: &[String],
) -> AppResult<()> {
    if mode.is_none() && !ids.is_empty() {
        return Err(AppError::BadRequest(
            "requested_service_ids requires service_access_mode=incremental".to_string(),
        ));
    }
    incremental_consent_service::validate_requested_ids(ids)
}

async fn validate_authorize_request(
    state: &AppState,
    params: &AuthorizeQuery,
) -> AppResult<(crate::models::oauth_client::OauthClient, String)> {
    validate_service_access_request(params.service_access_mode, &params.requested_service_ids)?;
    if params.response_type != "code" {
        return Err(AppError::BadRequest(
            "Only response_type=code is supported".to_string(),
        ));
    }

    if params.code_challenge.is_none() {
        return Err(AppError::BadRequest(
            "code_challenge is required (PKCE)".to_string(),
        ));
    }

    match params.code_challenge_method.as_deref() {
        Some("S256") => {}
        Some(_) => {
            return Err(AppError::BadRequest(
                "Only S256 code_challenge_method is supported".to_string(),
            ));
        }
        None => {
            return Err(AppError::BadRequest(
                "code_challenge_method is required (must be S256)".to_string(),
            ));
        }
    }

    let client =
        oauth_service::validate_client(&state.db, &params.client_id, &params.redirect_uri).await?;
    let validated_scope =
        oauth_service::resolve_authorize_scope_for_client(params.scope.as_deref(), &client)?;

    Ok((client, validated_scope))
}

/// Build a 302 Found response (RFC 6749 requires 302, not 307).
/// Includes Referrer-Policy: no-referrer to prevent leaking the authorization
/// code or other query parameters via the Referer header.
fn redirect_302(uri: &str) -> Response {
    Response::builder()
        .status(StatusCode::FOUND)
        .header(header::LOCATION, uri)
        .header(header::REFERRER_POLICY, "no-referrer")
        .body(axum::body::Body::empty())
        .unwrap()
}

/// Check whether a redirect URI targets a loopback address (MCP/CLI clients).
/// Returns true for redirect URIs where the browser should show a friendly
/// success page instead of a bare 302. This covers:
/// - Loopback redirects (http://127.0.0.1/...) where the local callback server
///   typically renders a blank page
/// - Custom URI schemes (cursor://, vscode://) where the browser can't render
///   anything after the OS handles the protocol
fn needs_success_page(uri: &str) -> bool {
    let Ok(parsed) = oauth_service::validate_redirect_uri_scheme(uri) else {
        return false;
    };
    // Custom URI scheme (cursor://, vscode://, claude-code://, etc.)
    if !matches!(parsed.scheme(), "http" | "https") {
        return true;
    }
    // Loopback redirect
    parsed.scheme() == "http"
        && matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

/// Render a branded HTML page that confirms authentication succeeded and
/// auto-redirects to the callback URI.  The MCP client's local callback
/// server receives the code via the redirect while the user sees a clear
/// success message instead of a blank white page.
///
/// Uses a meta refresh and visible link for the protocol handoff. Browser
/// engines treat the refresh as a new navigation, so it is not subject to the
/// submitting form's cross-origin `form-action` redirect-chain restriction;
/// the link covers browsers that decline custom-scheme meta refreshes. The
/// shared renderer permits inline style only and never executable script.
fn oauth_success_page(redirect_url: &str) -> Response {
    // This page is also used by authorization GETs with existing consent and
    // by native callbacks. Keep the destination under the same execution-time
    // policy used by client admission, and use the shared script-free renderer.
    crate::handlers::oauth_consent_response::redirect_interstitial(
        redirect_url,
        "Authentication successful",
        "Redirecting you back to the application…",
        2,
    )
}

/// Returns true when the request explicitly asks for JSON (API / XHR clients).
pub(crate) fn accepts_json(headers: &HeaderMap) -> bool {
    headers
        .get("accept")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.contains("application/json"))
        .unwrap_or(false)
}

fn has_non_par_authorize_params(params: &AuthorizeQuery) -> bool {
    !params.response_type.is_empty()
        || !params.redirect_uri.is_empty()
        || params.scope.is_some()
        || params.state.is_some()
        || params.code_challenge.is_some()
        || params.code_challenge_method.is_some()
        || params.nonce.is_some()
        || params.external_subject_platform.is_some()
        || params.external_subject_tenant.is_some()
        || params.external_subject_external_user_id.is_some()
        || params.service_access_mode.is_some()
        || params.include_granted_scopes
        || !params.requested_service_ids.is_empty()
        || params.binding_grant_id.is_some()
        || params.prompt.is_some()
        || !params.resource.is_empty()
}

async fn resolve_pushed_authorize_params(
    state: &AppState,
    params: AuthorizeQuery,
) -> AppResult<AuthorizeQuery> {
    let Some(request_uri) = params.request_uri.as_deref() else {
        return Ok(params);
    };

    if has_non_par_authorize_params(&params) {
        tracing::warn!(
            client_id = %params.client_id,
            "Ignoring authorize query parameters supplied alongside request_uri"
        );
    }

    let record = par_service::consume_request(&state.db, request_uri, &params.client_id).await?;
    let external_subject_platform = record
        .external_subject
        .as_ref()
        .map(|subject| subject.platform.clone());
    let external_subject_tenant = record
        .external_subject
        .as_ref()
        .and_then(|subject| subject.tenant.clone());
    let external_subject_external_user_id = record
        .external_subject
        .as_ref()
        .map(|subject| subject.external_user_id.clone());

    Ok(AuthorizeQuery {
        response_type: record.response_type,
        client_id: record.client_id,
        redirect_uri: record.redirect_uri,
        scope: record.scope,
        state: record.state,
        code_challenge: record.code_challenge,
        code_challenge_method: record.code_challenge_method,
        nonce: record.nonce,
        external_subject_platform,
        external_subject_tenant,
        external_subject_external_user_id,
        binding_grant_id: record.binding_grant_id,
        service_access_mode: record.service_access_mode,
        include_granted_scopes: record.service_access_mode.is_some(),
        requested_service_ids: record.requested_service_ids,
        incremental_consent: None,
        machine_approval_request_id: None,
        consent_request_iat: None,
        consent_request_fence: None,
        prompt: record.prompt,
        resource: record.resources,
        request_uri: None,
    })
}

/// Reconstruct the full authorize URL so it can be used as a `return_to` target
/// after the user logs in on the frontend.
fn build_authorize_url(base_url: &str, params: &AuthorizeQuery) -> String {
    let base_url = base_url.trim_end_matches('/');
    if let Some(request_uri) = params.request_uri.as_deref() {
        return format!(
            "{}/oauth/authorize?client_id={}&request_uri={}",
            base_url,
            urlencoding::encode(&params.client_id),
            urlencoding::encode(request_uri),
        );
    }

    let mut url = format!(
        "{}/oauth/authorize?response_type={}&client_id={}&redirect_uri={}",
        base_url,
        urlencoding::encode(&params.response_type),
        urlencoding::encode(&params.client_id),
        urlencoding::encode(&params.redirect_uri),
    );

    if let Some(ref scope) = params.scope {
        url.push_str(&format!("&scope={}", urlencoding::encode(scope)));
    }
    if let Some(ref state) = params.state {
        url.push_str(&format!("&state={}", urlencoding::encode(state)));
    }
    if let Some(ref cc) = params.code_challenge {
        url.push_str(&format!("&code_challenge={}", urlencoding::encode(cc)));
    }
    if let Some(ref ccm) = params.code_challenge_method {
        url.push_str(&format!(
            "&code_challenge_method={}",
            urlencoding::encode(ccm)
        ));
    }
    if let Some(ref nonce) = params.nonce {
        url.push_str(&format!("&nonce={}", urlencoding::encode(nonce)));
    }
    if let Some(ref platform) = params.external_subject_platform
        && !platform.is_empty()
    {
        url.push_str(&format!(
            "&external_subject_platform={}",
            urlencoding::encode(platform)
        ));
    }
    if let Some(ref tenant) = params.external_subject_tenant
        && !tenant.is_empty()
    {
        url.push_str(&format!(
            "&external_subject_tenant={}",
            urlencoding::encode(tenant)
        ));
    }
    if let Some(ref external_user_id) = params.external_subject_external_user_id
        && !external_user_id.is_empty()
    {
        url.push_str(&format!(
            "&external_subject_external_user_id={}",
            urlencoding::encode(external_user_id)
        ));
    }
    if let Some(ref binding_grant_id) = params.binding_grant_id {
        url.push_str(&format!(
            "&binding_grant_id={}",
            urlencoding::encode(binding_grant_id)
        ));
    }
    if let Some(ref prompt) = params.prompt {
        url.push_str(&format!("&prompt={}", urlencoding::encode(prompt)));
    }
    if params.service_access_mode.is_some() {
        url.push_str("&service_access_mode=incremental");
    }
    if params.include_granted_scopes {
        url.push_str("&include_granted_scopes=true");
    }
    for id in &params.requested_service_ids {
        url.push_str(&format!(
            "&requested_service_ids={}",
            urlencoding::encode(id)
        ));
    }
    for resource in &params.resource {
        url.push_str(&format!("&resource={}", urlencoding::encode(resource)));
    }

    url
}

/// Build the callback redirect URL with code and optional state.
fn build_callback_url(params: &AuthorizeQuery, code: &str) -> String {
    let separator = if params.redirect_uri.contains('?') {
        '&'
    } else {
        '?'
    };
    let mut url = format!(
        "{}{separator}code={}",
        params.redirect_uri,
        urlencoding::encode(code)
    );
    if let Some(ref state_param) = params.state {
        url.push_str(&format!("&state={}", urlencoding::encode(state_param)));
    }
    url
}

fn build_callback_error_url(params: &AuthorizeQuery, error: &str, description: &str) -> String {
    let separator = if params.redirect_uri.contains('?') {
        '&'
    } else {
        '?'
    };
    let mut url = format!(
        "{}{separator}error={}&error_description={}",
        params.redirect_uri,
        urlencoding::encode(error),
        urlencoding::encode(description),
    );
    if let Some(ref state_param) = params.state {
        url.push_str(&format!("&state={}", urlencoding::encode(state_param)));
    }
    url
}

fn incremental_error_callback(params: &AuthorizeQuery, error: &AppError) -> Response {
    tracing::warn!(client_id = %params.client_id, reason = error.error_key(), "Incremental consent failed");
    let code = match error {
        AppError::Conflict(_) | AppError::InvalidTarget(_) => "interaction_required",
        _ => "server_error",
    };
    redirect_302(&build_callback_error_url(
        params,
        code,
        "Service access could not be confirmed. Restart authorization.",
    ))
}

fn incremental_authorize_error_callback(params: &AuthorizeQuery, error: &AppError) -> Response {
    let code = match error {
        AppError::InvalidScope(_) => "invalid_scope",
        AppError::InvalidTarget(_) => "invalid_target",
        AppError::BadRequest(_) | AppError::ValidationError(_) => "invalid_request",
        AppError::Conflict(_) => "interaction_required",
        _ => "server_error",
    };
    tracing::warn!(client_id = %params.client_id, reason = error.error_key(), "Incremental authorization failed");
    redirect_302(&build_callback_error_url(
        params,
        code,
        "Authorization could not be completed. Restart authorization.",
    ))
}

/// Malformed authorize queries get fixed public text in browser and API modes;
/// query deserialization errors can echo submitted values (CASA 6.2.1).
fn authorize_query_rejected(
    frontend_url: &str,
    is_browser_mode: bool,
) -> Result<Response, AppError> {
    tracing::warn!(is_browser_mode, "OAuth authorize query rejected");
    if is_browser_mode {
        return Ok(redirect_302(&frontend_error_url(
            frontend_url,
            "invalid_request",
        )));
    }
    Err(AppError::BadRequest(
        "The authorization request parameters are invalid.".into(),
    ))
}

fn frontend_error_url(frontend_url: &str, code: &str) -> String {
    format!(
        "{}/error?code={}&message={}",
        frontend_url.trim_end_matches('/'),
        urlencoding::encode(code),
        urlencoding::encode(public_authorization_description(code)),
    )
}

/// Browser redirects carry only the stable code and fixed public text. Error
/// details stay in access-controlled logs (CASA 6.2.1).
fn public_authorization_description(code: &str) -> &'static str {
    match code {
        "invalid_request" => "The authorization request is invalid.",
        "bad_request" => "Restart authorization from the application and try again.",
        "validation_error" => "Verify the authorization parameters and retry from the application.",
        "unauthorized" => "Sign in and retry authorization.",
        "authentication_failed" => "Sign in again and restart authorization.",
        "forbidden" => "Use an account with access to the requested application or service.",
        "mfa_required" => "Complete multi-factor authentication and restart authorization.",
        "mfa_step_up_required" => {
            "Verify this session with your authenticator and retry authorization."
        }
        "consent_required" => "Restart authorization and review the requested permissions.",
        "conflict" => "Your authorization details changed. Start a new authorization request.",
        "social_auth_deactivated" => {
            "Contact your administrator to restore account access before retrying."
        }
        "invalid_redirect_uri" => {
            "Contact the application developer to verify its registered redirect URI."
        }
        "not_found" => "Confirm you are using the correct application and restart authorization.",
        "invalid_scope" => "The requested scope is invalid. Contact the application developer.",
        "invalid_target" => "Verify the requested resource is available to this account and retry.",
        "pkce_verification_failed" => "PKCE verification failed. Restart authorization.",
        "required_service_not_connected" => {
            "Connect the required service, then retry authorization."
        }
        "oauth_authority_unavailable" => {
            "Authorization is temporarily unavailable. Try again shortly."
        }
        "rate_limited" => "Wait a moment and retry authorization.",
        _ => "Authorization could not be completed. Restart authorization.",
    }
}

fn build_frontend_authorization_error_url(frontend_url: &str, err: &AppError) -> String {
    let mut url = frontend_error_url(frontend_url, err.error_key());

    if let AppError::RequiredServiceNotConnected {
        service_slug,
        service_name,
    } = err
    {
        url.push_str(&format!(
            "&service_slug={}&service_name={}",
            urlencoding::encode(service_slug),
            urlencoding::encode(service_name),
        ));
    }

    url
}

fn normalize_allowed_service_ids(ids: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut normalized = Vec::new();

    for id in ids {
        let trimmed = id.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            normalized.push(trimmed.to_string());
        }
    }

    normalized
}

async fn validate_allowed_service_ids(
    db: &mongodb::Database,
    user_id: &str,
    allowed_service_ids: &[String],
) -> AppResult<()> {
    if !oauth_resource_service::validate_grantable_service_ids(db, user_id, allowed_service_ids)
        .await?
    {
        return Err(AppError::BadRequest(
            "Selected service access contains an unknown service".to_string(),
        ));
    }

    Ok(())
}

/// Per-user resolution of an app's declared default catalog services,
/// computed when the consent redirect is built. Pure UI hint: the consent
/// page seeds its summary/selection from these, but the decision POST is
/// still ownership-validated server-side.
#[derive(Debug, Default)]
struct AppDefaultServiceHints {
    /// Proxyable personal or org-inherited UserService ids matching the
    /// app's declared catalog slugs -- pre-selected on the consent screen.
    preselect_service_ids: Vec<String>,
    /// Human-readable names of declared catalog services the user has no
    /// matching service for -- shown as unmatched on the consent screen.
    unmatched_names: Vec<String>,
    /// Services resolved from RFC 8707 resource parameters. These are required
    /// by the app and cannot be removed independently of denying the request.
    required_service_ids: Vec<String>,
    /// Service grant currently held by the reviewed broker binding.
    current_binding_service_ids: Vec<String>,
    current_binding_allow_all_services: bool,
    binding_review: bool,
}

impl AppDefaultServiceHints {
    fn include_flow_grants(
        &mut self,
        resolved_resources: Option<&oauth_resource_service::ResolvedOAuthResources>,
        binding_grant: Option<&oauth_broker_service::BindingGrantSnapshot>,
    ) {
        self.required_service_ids = resolved_resources
            .map(|resolved| resolved.service_ids.clone())
            .unwrap_or_default();
        if let Some(binding_grant) = binding_grant {
            self.binding_review = true;
            self.current_binding_service_ids = binding_grant.allowed_service_ids.clone();
            self.current_binding_allow_all_services = binding_grant.allow_all_services;
        }
    }
}

async fn review_app_default_service_hints(
    state: &AppState,
    client: &crate::models::oauth_client::OauthClient,
    auth: &AuthUser,
    silent: bool,
) -> AppResult<AppDefaultServiceHints> {
    let user_id = auth.user_id.to_string();
    // The JSON authorize path can return a consent URL even for a silent probe.
    if !silent
        && auth.auth_method == AuthMethod::Session
        && !client.default_service_catalog_slugs.is_empty()
        && let Err(err) = crate::services::unified_key_service::auto_provision_personal_services(
            &state.db, &user_id,
        )
        .await
    {
        tracing::warn!(
            reason = err.error_key(),
            "OAuth consent provisioning failed, matching existing connections"
        );
    }
    resolve_app_default_service_hints(state, client, &user_id).await
}

/// Resolve `client.default_service_catalog_slugs` against the consenting
/// user's grantable services: catalog slug -> DownstreamService id ->
/// visible/proxyable UserServices with that `catalog_service_id`.
async fn resolve_app_default_service_hints(
    state: &AppState,
    client: &crate::models::oauth_client::OauthClient,
    user_id: &str,
) -> AppResult<AppDefaultServiceHints> {
    use futures::TryStreamExt as _;

    if client.default_service_catalog_slugs.is_empty() {
        return Ok(AppDefaultServiceHints::default());
    }

    let catalog_docs: Vec<crate::models::downstream_service::DownstreamService> = state
        .db
        .collection(crate::models::downstream_service::COLLECTION_NAME)
        .find(doc! {
            "slug": { "$in": &client.default_service_catalog_slugs },
            "is_active": true,
        })
        .await?
        .try_collect()
        .await?;

    let catalog_ids: Vec<String> = catalog_docs.iter().map(|d| d.id.clone()).collect();
    let user_services: Vec<UserService> = if catalog_ids.is_empty() {
        Vec::new()
    } else {
        user_service_service::list_user_services_with_sources(&state.db, user_id)
            .await?
            .into_iter()
            .filter_map(|entry| {
                let allowed = match &entry.source {
                    user_service_service::CredentialSource::Personal => true,
                    user_service_service::CredentialSource::Org { allowed, .. } => *allowed,
                };
                let catalog_id = entry.service.catalog_service_id.as_deref()?;
                if allowed && catalog_ids.iter().any(|id| id == catalog_id) {
                    Some(entry.service)
                } else {
                    None
                }
            })
            .collect()
    };

    let matched_catalog_ids: std::collections::HashSet<&str> = user_services
        .iter()
        .filter_map(|s| s.catalog_service_id.as_deref())
        .collect();
    let unmatched_names = catalog_docs
        .iter()
        .filter(|d| !matched_catalog_ids.contains(d.id.as_str()))
        .map(|d| d.name.clone())
        .collect();

    Ok(AppDefaultServiceHints {
        preselect_service_ids: user_services.into_iter().map(|s| s.id).collect(),
        unmatched_names,
        ..AppDefaultServiceHints::default()
    })
}

async fn build_review_consent_url(
    state: &AppState,
    user_id: &str,
    params: &AuthorizeQuery,
    client_name: &str,
    validated_scope: &str,
    hints: &AppDefaultServiceHints,
) -> AppResult<String> {
    let mut signed_params = params.clone();
    signed_params.consent_request_fence =
        Some(consent_service::consent_request_fence(&state.db, user_id, &params.client_id).await?);
    let signed = sign_consent_request(state, user_id, &signed_params, validated_scope)?;
    if params.service_access_mode.is_some() {
        let handle = oauth_consent_request_service::create(&state.db, user_id, &signed).await?;
        return Ok(format!(
            "{}/oauth-consent?service_access_mode=incremental&consent_request_id={handle}",
            state.config.frontend_url.trim_end_matches('/'),
        ));
    }
    Ok(build_consent_url(
        &state.config.frontend_url,
        params,
        client_name,
        validated_scope,
        Some(&signed),
        hints,
    ))
}

fn build_consent_url(
    frontend_url: &str,
    params: &AuthorizeQuery,
    client_name: &str,
    validated_scope: &str,
    consent_request: Option<&str>,
    default_service_hints: &AppDefaultServiceHints,
) -> String {
    let frontend_url = frontend_url.trim_end_matches('/');
    let mut url = format!(
        "{}/oauth-consent?response_type={}&client_id={}&client_name={}&redirect_uri={}",
        frontend_url,
        urlencoding::encode(&params.response_type),
        urlencoding::encode(&params.client_id),
        urlencoding::encode(client_name),
        urlencoding::encode(&params.redirect_uri),
    );

    url.push_str(&format!("&scope={}", urlencoding::encode(validated_scope)));

    if let Some(ref state) = params.state {
        url.push_str(&format!("&state={}", urlencoding::encode(state)));
    }
    if let Some(ref cc) = params.code_challenge {
        url.push_str(&format!("&code_challenge={}", urlencoding::encode(cc)));
    }
    if let Some(ref ccm) = params.code_challenge_method {
        url.push_str(&format!(
            "&code_challenge_method={}",
            urlencoding::encode(ccm),
        ));
    }
    if let Some(ref nonce) = params.nonce {
        url.push_str(&format!("&nonce={}", urlencoding::encode(nonce)));
    }
    if let Some(ref platform) = params.external_subject_platform
        && !platform.is_empty()
    {
        url.push_str(&format!(
            "&external_subject_platform={}",
            urlencoding::encode(platform)
        ));
    }
    if let Some(ref tenant) = params.external_subject_tenant
        && !tenant.is_empty()
    {
        url.push_str(&format!(
            "&external_subject_tenant={}",
            urlencoding::encode(tenant)
        ));
    }
    if let Some(ref external_user_id) = params.external_subject_external_user_id
        && !external_user_id.is_empty()
    {
        url.push_str(&format!(
            "&external_subject_external_user_id={}",
            urlencoding::encode(external_user_id)
        ));
    }
    if let Some(ref binding_grant_id) = params.binding_grant_id {
        url.push_str(&format!(
            "&binding_grant_id={}",
            urlencoding::encode(binding_grant_id)
        ));
    }
    if let Some(ref prompt) = params.prompt {
        url.push_str(&format!("&prompt={}", urlencoding::encode(prompt)));
    }
    if params.service_access_mode.is_some() {
        url.push_str("&service_access_mode=incremental");
    }
    for id in &params.requested_service_ids {
        url.push_str(&format!(
            "&requested_service_ids={}",
            urlencoding::encode(id)
        ));
    }
    for resource in &params.resource {
        url.push_str(&format!("&resource={}", urlencoding::encode(resource)));
    }
    for service_id in &default_service_hints.preselect_service_ids {
        url.push_str(&format!(
            "&preselect_service_ids={}",
            urlencoding::encode(service_id)
        ));
    }
    for name in &default_service_hints.unmatched_names {
        url.push_str(&format!(
            "&unmatched_defaults={}",
            urlencoding::encode(name)
        ));
    }
    for service_id in &default_service_hints.required_service_ids {
        url.push_str(&format!(
            "&required_service_ids={}",
            urlencoding::encode(service_id)
        ));
    }
    for service_id in &default_service_hints.current_binding_service_ids {
        url.push_str(&format!(
            "&current_binding_service_ids={}",
            urlencoding::encode(service_id)
        ));
    }
    if default_service_hints.current_binding_allow_all_services {
        url.push_str("&current_binding_allow_all_services=true");
    }
    if default_service_hints.binding_review {
        url.push_str("&binding_review=true");
    }
    if let Some(consent_request) = consent_request {
        url.push_str(&format!(
            "&consent_request={}",
            urlencoding::encode(consent_request)
        ));
    }

    url
}

/// Create an authorization code for the given user and OAuth parameters.
async fn issue_authorization_code(
    state: &AppState,
    auth_user: &crate::mw::auth::AuthUser,
    params: &AuthorizeQuery,
    validated_scope: &str,
    consent: &Consent,
    external_subject: Option<&ExternalSubjectRef>,
    code_service_access: Option<(bool, Vec<String>)>,
) -> AppResult<String> {
    super::login_client_context::require_first_party_human(auth_user)?;
    let user_id_str = auth_user.user_id.to_string();
    let protected_consent =
        Some(consent_service::ensure_issuance_reference(&state.db, consent).await?);
    if let Some(snapshot) = &params.incremental_consent {
        incremental_consent_service::validate_current(
            &state.db,
            &user_id_str,
            &params.client_id,
            snapshot,
            params.binding_grant_id.as_deref(),
            external_subject,
        )
        .await?;
        let code = oauth_service::create_authorization_code_with_consent(
            &state.db,
            &params.client_id,
            &user_id_str,
            &params.redirect_uri,
            &snapshot.scopes,
            params.code_challenge.as_deref(),
            params.code_challenge_method.as_deref(),
            params.nonce.as_deref(),
            external_subject,
            params.binding_grant_id.as_deref(),
            &[],
            &snapshot.current_service_ids,
            snapshot.allow_all_services,
            Some(snapshot),
            protected_consent.as_ref(),
        )
        .await?;
        audit_service::log_for_user(
            state.db.clone(),
            auth_user,
            "oauth_code_issued",
            Some(serde_json::json!({
                "client_id": params.client_id,
                "scope": snapshot.scopes,
                "service_access_mode": "incremental",
                "allow_all_services": snapshot.allow_all_services,
                "allowed_service_ids_count": snapshot.current_service_ids.len(),
            })),
        );
        return Ok(code);
    }
    let resolved_resources = oauth_resource_service::resolve_requested_resources(
        &state.db,
        &state.config,
        &user_id_str,
        non_empty_resources(&params.resource),
    )
    .await?;
    // The NyxID MCP endpoint resource is narrowing-neutral (NyxID#1226): an
    // mcp-only request takes the same arms as an omitted `resource`, with the
    // canonical `{BASE_URL}/mcp` URI carried into the grant's resource list.
    let mcp_resource_uri = resolved_resources
        .as_ref()
        .and_then(|resolved| resolved.mcp_resource_uri.clone());
    let service_resources = resolved_resources.filter(|resolved| !resolved.service_ids.is_empty());
    let (code_allow_all, code_allowed_ids) = code_service_access
        .map(|(allow_all, ids)| (allow_all, Some(ids)))
        .unwrap_or((
            consent.allow_all_services,
            consent.allowed_service_ids.clone(),
        ));
    let (mut resource_uris, allowed_service_ids, service_restricted) =
        match (service_resources, code_allowed_ids.as_ref()) {
            (Some(resolved), _) if code_allow_all => {
                (resolved.resource_uris, resolved.service_ids, true)
            }
            (Some(resolved), Some(consented_ids)) => {
                let allowed = intersect_service_ids(&resolved.service_ids, consented_ids);
                let resources = resolved
                    .resource_uris
                    .into_iter()
                    .zip(resolved.service_ids)
                    .filter_map(|(resource, service_id)| {
                        allowed
                            .iter()
                            .any(|id| id == &service_id)
                            .then_some(resource)
                    })
                    .collect::<Vec<_>>();
                (resources, allowed, true)
            }
            (Some(_), None) => (Vec::new(), Vec::new(), true),
            (None, _) if code_allow_all => (Vec::new(), Vec::new(), false),
            (None, Some(consented_ids)) => (Vec::new(), consented_ids.clone(), true),
            (None, None) => (Vec::new(), Vec::new(), true),
        };
    if let Some(mcp) = mcp_resource_uri {
        resource_uris.push(mcp);
    }
    let code = oauth_service::create_authorization_code_with_consent(
        &state.db,
        &params.client_id,
        &user_id_str,
        &params.redirect_uri,
        validated_scope,
        params.code_challenge.as_deref(),
        params.code_challenge_method.as_deref(),
        params.nonce.as_deref(),
        external_subject,
        params.binding_grant_id.as_deref(),
        &resource_uris,
        &allowed_service_ids,
        // AuthorizationCode stores the allow-all flag, while this path
        // tracks whether the grant is service-restricted.
        !service_restricted,
        None,
        protected_consent.as_ref(),
    )
    .await?;

    let mut event_data = serde_json::json!({
        "client_id": params.client_id,
        "scope": validated_scope,
        "allow_all_services": !service_restricted,
        "allowed_service_ids_count": allowed_service_ids.len(),
    });
    if !resource_uris.is_empty()
        && let Some(obj) = event_data.as_object_mut()
    {
        obj.insert("resources".to_string(), serde_json::json!(resource_uris));
        obj.insert(
            "allowed_service_ids".to_string(),
            serde_json::json!(allowed_service_ids),
        );
    }
    if let Some(external_subject) = external_subject
        && let Some(obj) = event_data.as_object_mut()
    {
        obj.insert(
            "external_subject_platform".to_string(),
            serde_json::Value::String(external_subject.platform.clone()),
        );
    }

    // Audit log the authorization code issuance
    let _ = user_id_str;
    audit_service::log_for_user(
        state.db.clone(),
        auth_user,
        "oauth_code_issued",
        Some(event_data),
    );

    Ok(code)
}

/// POST /oauth/par
pub async fn pushed_authorization_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(body): Form<PushedAuthorizationRequestForm>,
) -> AppResult<(StatusCode, Json<PushedAuthorizationRequestResponse>)> {
    let basic = parse_basic_client_credentials(&headers)?;
    let (client_id, client_secret) = match (basic, body.client_id, body.client_secret) {
        (Some((id, _)), Some(form_id), _) if form_id != id => {
            return Err(AppError::BadRequest(
                "client_id does not match authenticated client".to_string(),
            ));
        }
        (Some((id, secret)), _, _) => (id, secret),
        (None, Some(id), Some(secret)) => (id, secret),
        _ => {
            return Err(AppError::Unauthorized(
                "Missing client credentials".to_string(),
            ));
        }
    };

    oauth_service::authenticate_client(&state.db, &client_id, Some(&client_secret)).await?;
    let client = oauth_service::validate_client(&state.db, &client_id, &body.redirect_uri).await?;
    let scope = if client.created_by.as_deref() == Some("dynamic_registration") {
        let known =
            oauth_client_service::known_dcr_scopes(body.scope.as_deref().unwrap_or_default())?;
        oauth_service::validate_scopes(&known, &client.allowed_scopes)?;
        (!known.is_empty()).then_some(known)
    } else {
        body.scope.clone()
    };

    if body.response_type != "code" {
        return Err(AppError::BadRequest(
            "Unsupported response_type".to_string(),
        ));
    }

    if let Some(method) = body.code_challenge_method.as_deref()
        && method != "S256"
    {
        return Err(AppError::BadRequest(
            "Only S256 code_challenge_method is supported".to_string(),
        ));
    }

    let external_subject = validate_external_subject_params(
        body.external_subject_platform.as_deref(),
        body.external_subject_tenant.as_deref(),
        body.external_subject_external_user_id.as_deref(),
    )?;
    let service_access_mode = body.service_access_mode.or_else(|| {
        body.include_granted_scopes
            .then_some(ServiceAccessMode::Incremental)
    });
    validate_service_access_request(service_access_mode, &body.requested_service_ids)?;
    if let Some(binding_grant_id) = body.binding_grant_id.as_deref()
        && ((external_subject.is_none() && service_access_mode.is_none())
            || !oauth_broker_service::is_binding_hash(binding_grant_id))
    {
        return Err(AppError::InvalidTarget(
            "binding grant review requires a valid external subject and binding hash".to_string(),
        ));
    }
    for resource in &body.resource {
        oauth_resource_service::validate_resource_uri(resource)?;
    }

    let (request_uri, expires_in) = par_service::create_request_with_service_access(
        &state.db,
        &client_id,
        &body.response_type,
        &body.redirect_uri,
        scope.as_deref(),
        body.state.as_deref(),
        body.code_challenge.as_deref(),
        body.code_challenge_method.as_deref(),
        body.nonce.as_deref(),
        body.prompt.as_deref(),
        &body.resource,
        external_subject,
        body.binding_grant_id.as_deref(),
        service_access_mode,
        &body.requested_service_ids,
    )
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(PushedAuthorizationRequestResponse {
            request_uri,
            expires_in,
        }),
    ))
}

/// An app chooses its issuer by the address it uses. The discovery document
/// at that address names the same issuer, so the two always agree. An explicit
/// choice on the client still wins.
fn follow_issuer_address(
    mut state: AppState,
    address: Option<axum::Extension<IssuerAddress>>,
) -> AppState {
    if let Some(axum::Extension(IssuerAddress(issuer))) = address {
        state.config.domain_aliases.request_issuer = Some(issuer);
    }
    state
}

/// POST /oauth/token
///
/// OAuth 2.0 Token Endpoint (RFC 6749 §5).
///
/// Error responses use RFC 6749 §5.2 format (`error` + `error_description`)
/// instead of the application's internal `ErrorResponse` format, because
/// standard OAuth/OIDC client libraries depend on the standard error shape.
pub async fn token(
    AuditIp(ip): AuditIp,
    State(state): State<AppState>,
    address: Option<axum::Extension<IssuerAddress>>,
    tele: TelemetryContext,
    headers: HeaderMap,
    Form(body): Form<TokenRequest>,
) -> Response {
    let state = follow_issuer_address(state, address);
    for id in body.client_id.as_deref().into_iter().chain(
        parse_basic_client_credentials(&headers)
            .ok()
            .flatten()
            .as_ref()
            .map(|(id, _)| id.as_str()),
    ) {
        if let Err(err) = crate::services::assistant_workspaces::ordinary_client(id) {
            return oauth_error_response(err);
        }
    }
    if let Some(id) = body.client_id.as_deref()
        && browser_sso_provider::is_configured(&state.config, id)
    {
        let result = redeem_browser_sso(&state, &headers, &body, id).await;
        let response = match result {
            Ok(tokens) => Json(tokens).into_response(),
            Err(error) => oauth_error_response(error),
        };
        return crate::mw::browser_cookies::private_response(response);
    }
    match token_inner(ip, &state, &tele, &headers, body).await {
        Ok(json) => json.into_response(),
        Err(err) => oauth_error_response(err),
    }
}

async fn redeem_browser_sso(
    state: &AppState,
    headers: &HeaderMap,
    body: &TokenRequest,
    client_id: &str,
) -> AppResult<browser_sso_provider::RestrictedTokens> {
    if body.grant_type != "authorization_code"
        || !body.resource.is_empty()
        || body.scope.is_some()
        || body.subject_token.is_some()
        || body.subject_token_type.is_some()
        || body.refresh_token.is_some()
        || body.provider.is_some()
        || body.allow_all_services.is_some()
        || !body.allowed_service_ids.is_empty()
        || body.allow_all_nodes.is_some()
        || !body.allowed_node_ids.is_empty()
        || headers.contains_key(header::AUTHORIZATION)
        || headers.contains_key("DPoP")
    {
        return Err(AppError::BadRequest(
            "Unsupported browser SSO token request".into(),
        ));
    }
    browser_sso_provider::redeem(
        state,
        client_id,
        body.client_secret
            .as_deref()
            .ok_or_else(browser_sso_provider::denied)?,
        body.code
            .as_deref()
            .ok_or_else(browser_sso_provider::invalid_grant)?,
        body.redirect_uri
            .as_deref()
            .ok_or_else(browser_sso_provider::invalid_grant)?,
        body.code_verifier
            .as_deref()
            .ok_or_else(browser_sso_provider::invalid_grant)?,
    )
    .await
}

fn authorization_code_grant_error(error: AppError) -> AppError {
    match error {
        AppError::Conflict(_) => AppError::ExternalTokenInvalid(
            "Authorization grant has changed or been revoked".to_string(),
        ),
        other => other,
    }
}

/// RFC 6749 §5.2: a refresh token that is malformed, expired, revoked,
/// rotated away, unknown, or no longer covered by consent is `invalid_grant`.
/// MCP clients (Claude Code,
/// Codex, web connectors) answer `invalid_grant` by discarding their tokens
/// and asking the user to sign in again. `invalid_client` would make them
/// discard their client registration too, and other codes leave them failing
/// silently. A deactivated issuing client (`AuthenticationFailed`) stays
/// `invalid_client` so the client re-registers.
fn refresh_token_grant_error(error: AppError) -> AppError {
    match error.into_refresh_source() {
        AppError::Unauthorized(message) | AppError::Conflict(message) => {
            AppError::ExternalTokenInvalid(message)
        }
        AppError::TokenExpired => {
            AppError::ExternalTokenInvalid("Refresh token has expired".to_string())
        }
        other => other,
    }
}

// TODO(telemetry): all grant branches blocked — see TELEMETRY.md §6.5
// (oauth.token_issued). The four `/oauth/token` grant-type branches
// (`authorization_code`, `refresh_token`, `client_credentials`, social
// `urn:ietf:params:oauth:grant-type:token-exchange`) do not emit
// `OauthTokenIssued` in Part 2. Lift this once §6.5 is resolved.
async fn token_inner(
    ip: Option<String>,
    state: &AppState,
    tele: &TelemetryContext,
    headers: &HeaderMap,
    body: TokenRequest,
) -> AppResult<Json<TokenResponse>> {
    match body.grant_type.as_str() {
        "authorization_code" => {
            let code = body
                .code
                .as_deref()
                .ok_or_else(|| AppError::BadRequest("Missing code parameter".to_string()))?;

            let redirect_uri = body.redirect_uri.as_deref().ok_or_else(|| {
                AppError::BadRequest("Missing redirect_uri parameter".to_string())
            })?;

            let client_id_str = body
                .client_id
                .as_deref()
                .ok_or_else(|| AppError::BadRequest("Missing client_id parameter".to_string()))?;

            let sender_constraint = sender_constraint_from_headers(state, headers).await?;
            let dpop_jkt = sender_constraint
                .as_ref()
                .and_then(|cnf| cnf.jkt.as_deref());
            let mtls_x5t_s256 = sender_constraint
                .as_ref()
                .and_then(|cnf| cnf.x5t_s256.as_deref());

            let exchanged = oauth_service::exchange_authorization_code(
                &state.db,
                &state.config,
                &state.jwt_keys,
                state.code_broker_requirements(),
                state.refresh_code_broker_requirements(),
                code,
                client_id_str,
                redirect_uri,
                body.code_verifier.as_ref().map(|s| s.as_str()),
                body.client_secret.as_ref().map(|s| s.as_str()),
                Some(oauth_broker_service::BROKER_ACCESS_TTL_SECS),
                non_empty_resources(&body.resource),
                dpop_jkt,
                mtls_x5t_s256,
            )
            .await
            .map_err(authorization_code_grant_error)?;
            let broker_require_sender_constraint = exchanged.broker_require_sender_constraint;

            if exchanged.broker_capability_enabled {
                let granted_scopes: Vec<String> = exchanged
                    .granted_scope
                    .split_whitespace()
                    .map(str::to_string)
                    .collect();
                if broker_require_sender_constraint && sender_constraint.is_none() {
                    state
                        .db
                        .collection::<crate::models::refresh_token::RefreshToken>(
                            crate::models::refresh_token::COLLECTION_NAME,
                        )
                        .delete_one(doc! {
                            "jti": &exchanged.refresh_token_jti,
                            "client_id": client_id_str,
                            "user_id": &exchanged.user_id,
                        })
                        .await?;
                    audit_service::log_async(
                        state.db.clone(),
                        Some(exchanged.user_id.clone()),
                        "oauth_broker_binding_unpinned_create_rejected".to_string(),
                        Some(serde_json::json!({
                            "client_id": client_id_str,
                            "reason": "sender_constraint_required",
                            "scope_count": granted_scopes.len(),
                        })),
                        None,
                        None,
                        None,
                        None,
                    );
                    return Err(AppError::ExternalTokenInvalid("invalid_grant".to_string()));
                }
                let return_refresh_token = granted_scopes
                    .iter()
                    .any(|scope| scope == oauth_client_service::OFFLINE_ACCESS_SCOPE);
                let binding_refresh = if return_refresh_token {
                    oauth_service::issue_oauth_refresh_token(
                        &state.db,
                        &state.config,
                        &state.jwt_keys,
                        client_id_str,
                        &exchanged.user_id,
                        &exchanged.granted_scope,
                        &exchanged.refresh_token_resource_uris,
                        &exchanged.refresh_token_allowed_service_ids,
                        exchanged.refresh_token_allow_all_services,
                        exchanged.protected_consent.as_ref(),
                    )
                    .await?
                } else {
                    oauth_service::IssuedOAuthRefreshToken {
                        refresh_token: exchanged.refresh_token.clone(),
                        refresh_token_jti: exchanged.refresh_token_jti.clone(),
                    }
                };
                let binding_result: AppResult<_> = async {
                    let result = if let Some(binding_hash) = exchanged.binding_grant_id.as_deref() {
                        oauth_broker_service::update_binding_grant_with_version(
                            &state.db,
                            &state.encryption_keys,
                            client_id_str,
                            &exchanged.user_id,
                            binding_hash,
                            &binding_refresh.refresh_token,
                            &binding_refresh.refresh_token_jti,
                            &granted_scopes,
                            exchanged.external_subject.as_ref(),
                            exchanged.incremental_consent.as_ref(),
                        )
                        .await?;
                        (None, binding_hash.to_string(), true)
                    } else {
                        let (binding_id, binding_hash) = oauth_broker_service::create_binding(
                            &state.db,
                            &state.encryption_keys,
                            client_id_str,
                            &exchanged.user_id,
                            &binding_refresh.refresh_token,
                            &binding_refresh.refresh_token_jti,
                            &granted_scopes,
                            exchanged.external_subject.as_ref(),
                            sender_constraint.clone(),
                            broker_require_sender_constraint,
                        )
                        .await?;
                        (Some(binding_id), binding_hash, false)
                    };
                    if let Some(snapshot) = &exchanged.incremental_consent
                        && exchanged.binding_grant_id.is_none()
                    {
                        incremental_consent_service::validate_issued(
                            &state.db,
                            &exchanged.user_id,
                            client_id_str,
                            snapshot,
                            None,
                            exchanged.external_subject.as_ref(),
                        )
                        .await?;
                    }
                    Ok(result)
                }
                .await;
                let (binding_id, binding_hash, binding_updated) = match binding_result {
                    Ok(result) => result,
                    Err(error) => {
                        oauth_service::revoke_issued_refresh(
                            &state.db,
                            &binding_refresh.refresh_token_jti,
                        )
                        .await?;
                        oauth_service::revoke_issued_refresh(
                            &state.db,
                            &exchanged.refresh_token_jti,
                        )
                        .await?;
                        return Err(authorization_code_grant_error(error));
                    }
                };
                audit_service::log_async(
                    state.db.clone(),
                    Some(exchanged.user_id.clone()),
                    if binding_updated {
                        "oauth_broker_binding_grant_updated".to_string()
                    } else {
                        "oauth_broker_binding_issued".to_string()
                    },
                    Some(serde_json::json!({
                        "client_id": client_id_str,
                        "binding_hash": oauth_broker_service::binding_hash_prefix(&binding_hash),
                        "scope": &exchanged.granted_scope,
                        "sender_constraint": oauth_broker_service::sender_constraint_kind(
                            sender_constraint.as_ref(),
                        ),
                        "external_subject_platform": exchanged
                            .external_subject
                            .as_ref()
                            .map(|external_subject| external_subject.platform.clone()),
                    })),
                    ip,
                    crate::handlers::admin_helpers::extract_user_agent(headers),
                    None,
                    None,
                );

                return Ok(Json(TokenResponse {
                    access_token: exchanged.access_token,
                    token_type: if dpop_jkt.is_some() { "DPoP" } else { "Bearer" }.to_string(),
                    expires_in: oauth_broker_service::BROKER_ACCESS_TTL_SECS,
                    refresh_token: return_refresh_token.then_some(exchanged.refresh_token),
                    id_token: exchanged.id_token,
                    scope: Some(exchanged.granted_scope),
                    resource: response_resources(exchanged.resource_uris),
                    binding_id,
                    binding_updated: binding_updated.then_some(true),
                    issued_token_type: None,
                }));
            }

            Ok(Json(TokenResponse {
                access_token: exchanged.access_token,
                token_type: if dpop_jkt.is_some() { "DPoP" } else { "Bearer" }.to_string(),
                expires_in: state.config.jwt_access_ttl_secs,
                refresh_token: Some(exchanged.refresh_token),
                id_token: exchanged.id_token,
                scope: Some(exchanged.granted_scope),
                resource: response_resources(exchanged.resource_uris),
                binding_id: None,
                binding_updated: None,
                issued_token_type: None,
            }))
        }
        "refresh_token" => {
            let refresh = body.refresh_token.as_deref().ok_or_else(|| {
                AppError::BadRequest("Missing refresh_token parameter".to_string())
            })?;

            use crate::services::token_service::RefreshClient;
            let basic = parse_basic_client_credentials(headers);
            let credentials = match (
                &basic,
                body.client_id.as_deref(),
                body.client_secret.as_ref().map(|s| s.as_str()),
            ) {
                (Err(_), _, _) => RefreshClient::Invalid("invalid_basic"),
                (Ok(Some(_)), _, Some(_)) => RefreshClient::Invalid("ambiguous_credentials"),
                (Ok(Some((id, _))), Some(form), _) if id != form => {
                    RefreshClient::Invalid("conflicting_client_ids")
                }
                (Ok(Some((id, secret))), _, _) => RefreshClient::Identified(id, Some(secret)),
                (Ok(None), Some(id), secret) => RefreshClient::Identified(id, secret),
                (Ok(None), None, Some(_)) => RefreshClient::Invalid("missing_client_id"),
                (Ok(None), None, None) => RefreshClient::Unidentified,
            };
            let tokens = crate::services::token_service::refresh_tokens_for_client(
                &state.db,
                &state.config,
                &state.jwt_keys,
                refresh,
                Some(&state.mcp_sessions),
                non_empty_resources(&body.resource),
                credentials,
            )
            .await
            .map_err(refresh_token_grant_error)?;

            Ok(Json(TokenResponse {
                access_token: tokens.access_token,
                token_type: "Bearer".to_string(),
                expires_in: tokens.access_expires_in,
                refresh_token: Some(tokens.refresh_token),
                id_token: None,
                scope: None,
                resource: response_resources(tokens.resource_uris),
                binding_id: None,
                binding_updated: None,
                issued_token_type: None,
            }))
        }
        // RFC 8693 Token Exchange
        "urn:ietf:params:oauth:grant-type:token-exchange" => {
            let basic_client_credentials = parse_basic_client_credentials(headers)?;
            if let (Some(form_client_id), Some((basic_client_id, _))) =
                (body.client_id.as_deref(), basic_client_credentials.as_ref())
                && form_client_id != basic_client_id
            {
                return Err(AppError::Unauthorized(
                    "Invalid client credentials".to_string(),
                ));
            }
            let client_id = body
                .client_id
                .as_deref()
                .or_else(|| {
                    basic_client_credentials
                        .as_ref()
                        .map(|(client_id, _)| client_id.as_str())
                })
                .ok_or_else(|| AppError::BadRequest("Missing client_id".to_string()))?;
            let client_secret_for_auth =
                body.client_secret.as_ref().map(|s| s.as_str()).or_else(|| {
                    basic_client_credentials
                        .as_ref()
                        .map(|(_, client_secret)| client_secret.as_str())
                });
            let subject_token = body
                .subject_token
                .as_deref()
                .ok_or_else(|| AppError::BadRequest("Missing subject_token".to_string()))?;
            let subject_token_type = body
                .subject_token_type
                .as_deref()
                .ok_or_else(|| AppError::BadRequest("Missing subject_token_type".to_string()))?;

            // Route based on `provider` presence:
            // - provider present: social token exchange (provider-specific token type validation)
            // - provider absent + access_token type: delegated token exchange
            if let Some(provider) = body.provider.as_deref() {
                let result = social_token_exchange_service::exchange_social_token(
                    &state.db,
                    &state.config,
                    &state.jwt_keys,
                    &state.jwks_cache,
                    &state.http_client,
                    client_id,
                    client_secret_for_auth,
                    subject_token,
                    subject_token_type,
                    provider,
                )
                .await?;

                emit_event(
                    state.telemetry.as_deref(),
                    &result.user_id_for_telemetry,
                    None,
                    tele,
                    TelemetryEvent::AuthTokenExchanged {
                        // Provider verification has validated the token type.
                        // Short canonical values survive telemetry scrubbing.
                        subject_token_type: subject_token_type
                            .trim_start_matches("urn:ietf:params:oauth:token-type:")
                            .to_string(),
                        exchange_provider: Some(provider.to_string()),
                    },
                )
                .await;
                if result.mobile_mfa_exempt {
                    emit_event(
                        state.telemetry.as_deref(),
                        &result.user_id_for_telemetry,
                        None,
                        tele,
                        TelemetryEvent::AuthMobileMfaExempted,
                    )
                    .await;
                }
                Ok(Json(TokenResponse {
                    access_token: result.access_token,
                    token_type: "Bearer".to_string(),
                    expires_in: result.expires_in,
                    refresh_token: Some(result.refresh_token),
                    id_token: result.id_token,
                    scope: Some(result.scope),
                    resource: None,
                    binding_id: None,
                    binding_updated: None,
                    issued_token_type: Some(
                        "urn:ietf:params:oauth:token-type:access_token".to_string(),
                    ),
                }))
            } else if subject_token_type == "urn:ietf:params:oauth:token-type:access_token" {
                // Existing: Delegated token exchange (NyxID access token -> delegated token)
                let client_secret = body
                    .client_secret
                    .as_ref()
                    .map(|s| s.as_str())
                    .or(client_secret_for_auth)
                    .ok_or_else(|| AppError::BadRequest("Missing client_secret".to_string()))?;

                let result = token_exchange_service::exchange_token_with_authority(
                    &state.db,
                    &state.config,
                    &state.jwt_keys,
                    client_id,
                    client_secret,
                    subject_token,
                    subject_token_type,
                    body.scope.as_deref(),
                    &body.resource,
                    body.allow_all_services,
                    &body.allowed_service_ids,
                    body.allow_all_nodes,
                    &body.allowed_node_ids,
                )
                .await?;

                audit_service::log_async(
                    state.db.clone(),
                    Some(result.user_id.clone()),
                    "token_exchange".to_string(),
                    Some(serde_json::json!({
                        "client_id": client_id,
                        "scope": &result.scope,
                    })),
                    ip,
                    crate::handlers::admin_helpers::extract_user_agent(headers),
                    None,
                    None,
                );

                emit_event(
                    state.telemetry.as_deref(),
                    &result.user_id,
                    None,
                    tele,
                    TelemetryEvent::AuthTokenExchanged {
                        subject_token_type: subject_token_type.to_string(),
                        exchange_provider: None,
                    },
                )
                .await;

                Ok(Json(TokenResponse {
                    access_token: result.access_token,
                    token_type: result.token_type,
                    expires_in: result.expires_in,
                    refresh_token: None,
                    id_token: None,
                    scope: Some(result.scope),
                    resource: None,
                    binding_id: None,
                    binding_updated: None,
                    issued_token_type: Some(result.issued_token_type),
                }))
            } else if subject_token_type == oauth_broker_service::BROKER_SUBJECT_TOKEN_TYPE {
                // RFC 8693 token exchange against an OauthBrokerBinding.
                let client = oauth_service::authenticate_client(
                    &state.db,
                    client_id,
                    client_secret_for_auth,
                )
                .await?;
                // Honor BOTH broker-mode triggers: the per-client admin flag
                // and the urn:nyxid:scope:broker_binding scope. Otherwise a
                // scope-opted-in client could issue bindings (commit #4 path
                // uses is_broker_client) but not exchange them.
                if !oauth_broker_service::is_broker_client_with_policy(
                    &client,
                    state.broker_require_admin_capability().await?,
                ) {
                    return Err(AppError::ExternalTokenInvalid("invalid_grant".to_string()));
                }

                let sender_constraint = sender_constraint_from_headers(state, headers).await?;
                let dpop_jkt = sender_constraint
                    .as_ref()
                    .and_then(|cnf| cnf.jkt.as_deref());
                let mtls_x5t_s256 = sender_constraint
                    .as_ref()
                    .and_then(|cnf| cnf.x5t_s256.as_deref());

                let result = oauth_broker_service::exchange_via_binding(
                    &state.db,
                    state.encryption_keys.clone(),
                    &state.http_client,
                    &state.jwt_keys,
                    crate::crypto::jwt::TokenIssuer::for_client(&state.config, &client),
                    state.broker_require_sender_constraint().await?,
                    client_id,
                    subject_token,
                    body.scope.as_deref(),
                    dpop_jkt,
                    mtls_x5t_s256,
                )
                .await?;

                let binding_hash =
                    crate::models::oauth_broker_binding::hash_binding_id(subject_token);
                audit_service::log_async(
                    state.db.clone(),
                    None,
                    "oauth_broker_binding_token_refreshed".to_string(),
                    Some(serde_json::json!({
                        "client_id": client_id,
                        "binding_hash": oauth_broker_service::binding_hash_prefix(&binding_hash),
                        "scope": &result.granted_scope,
                        "via_chain_follow": result.via_chain_follow,
                        "sender_constraint": oauth_broker_service::sender_constraint_kind(
                            sender_constraint.as_ref(),
                        ),
                    })),
                    ip,
                    crate::handlers::admin_helpers::extract_user_agent(headers),
                    None,
                    None,
                );

                Ok(Json(TokenResponse {
                    access_token: result.access_token,
                    token_type: result.token_type,
                    expires_in: result.expires_in,
                    refresh_token: None,
                    id_token: None,
                    scope: Some(result.granted_scope),
                    resource: None,
                    binding_id: None,
                    binding_updated: None,
                    issued_token_type: Some(result.issued_token_type),
                }))
            } else {
                Err(AppError::BadRequest(format!(
                    "Unsupported subject_token_type: {subject_token_type}"
                )))
            }
        }

        // OAuth2 Client Credentials Grant (service accounts)
        "client_credentials" => {
            let client_id = body
                .client_id
                .as_deref()
                .ok_or_else(|| AppError::BadRequest("Missing client_id".to_string()))?;
            let client_secret = body
                .client_secret
                .as_ref()
                .map(|s| s.as_str())
                .ok_or_else(|| AppError::BadRequest("Missing client_secret".to_string()))?;

            let result = service_account_service::authenticate_client_credentials(
                &state.db,
                &state.config,
                &state.jwt_keys,
                client_id,
                client_secret,
                body.scope.as_deref(),
            )
            .await;

            match result {
                Ok(response) => {
                    audit_service::log_async(
                        state.db.clone(),
                        None,
                        "sa.token_issued".to_string(),
                        Some(serde_json::json!({
                            "client_id": client_id,
                            "scope": &response.scope,
                        })),
                        ip,
                        extract_user_agent(headers),
                        None,
                        None,
                    );

                    Ok(Json(TokenResponse {
                        access_token: response.access_token,
                        token_type: response.token_type,
                        expires_in: response.expires_in,
                        refresh_token: None,
                        id_token: None,
                        scope: Some(response.scope),
                        resource: None,
                        binding_id: None,
                        binding_updated: None,
                        issued_token_type: None,
                    }))
                }
                Err(e) => {
                    audit_service::log_async(
                        state.db.clone(),
                        None,
                        "sa.auth_failed".to_string(),
                        Some(serde_json::json!({ "client_id": client_id })),
                        ip,
                        extract_user_agent(headers),
                        None,
                        None,
                    );
                    Err(e)
                }
            }
        }

        other => Err(AppError::UnsupportedGrantType(other.to_string())),
    }
}

/// GET /oauth/userinfo
///
/// OpenID Connect UserInfo Endpoint. Returns claims about the authenticated user.
/// Includes roles/groups/permissions if the token's scope includes those scopes.
pub async fn userinfo(State(state): State<AppState>, request: Request) -> AppResult<Response> {
    let (mut parts, _) = request.into_parts();
    if let Some(value) = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|header| header.to_str().ok())
        && let Some((scheme, token)) = value.split_once(' ')
        && scheme.eq_ignore_ascii_case("bearer")
        && browser_sso_provider::is_userinfo_token(token)
    {
        let subject = browser_sso_provider::subject(&state, token).await?;
        return Ok(crate::mw::browser_cookies::private_response(
            Json(serde_json::json!({"sub": subject})).into_response(),
        ));
    }
    let auth_user = AuthUser::from_request_parts(&mut parts, &state).await?;
    Ok(ordinary_userinfo(state, auth_user).await?.into_response())
}

async fn ordinary_userinfo(
    state: AppState,
    auth_user: AuthUser,
) -> AppResult<Json<UserinfoResponse>> {
    let user_id_str = auth_user.user_id.to_string();

    // Check scopes from the access token claims
    let scopes: Vec<&str> = auth_user.scope.split_whitespace().collect();
    let include_roles = scopes.contains(&"roles");
    let include_groups = scopes.contains(&"groups");

    // RBAC resolution is principal-aware (users OR service_accounts) so it works
    // for both a human user and a service-account subject.
    let (roles, groups, permissions) = if include_roles || include_groups {
        let rbac =
            crate::services::rbac_helpers::resolve_user_rbac(&state.db, &user_id_str).await?;
        (
            if include_roles {
                Some(rbac.role_slugs)
            } else {
                None
            },
            if include_groups {
                Some(rbac.group_slugs)
            } else {
                None
            },
            if include_roles {
                Some(rbac.permissions)
            } else {
                None
            },
        )
    } else {
        (None, None, None)
    };

    // Service accounts have no users doc; build the subject from the SA record so
    // an SA access token gets a 200 (with SA-resolved roles) instead of a 404.
    if auth_user.auth_method == AuthMethod::ServiceAccount {
        let sa = state
            .db
            .collection::<ServiceAccount>(SERVICE_ACCOUNTS)
            .find_one(doc! { "_id": &user_id_str })
            .await?
            .ok_or_else(|| AppError::NotFound("Service account not found".to_string()))?;
        return Ok(Json(UserinfoResponse {
            sub: sa.id,
            email: None,
            email_verified: None,
            name: Some(sa.name),
            picture: None,
            roles,
            groups,
            permissions,
            org_memberships: None,
        }));
    }

    let user = state
        .db
        .collection::<User>(USERS)
        .find_one(doc! { "_id": &user_id_str })
        .await?
        .ok_or_else(|| AppError::NotFound("User not found".to_string()))?;

    let org_memberships = if auth_user.auth_method == AuthMethod::AccessToken
        && user.user_type.is_person()
        && scopes.contains(&oauth_client_service::ORG_MEMBERSHIPS_SCOPE)
        && let Some(client_id) = auth_user.oauth_client_id.as_deref()
    {
        crate::services::oauth_token_authority_service::userinfo_org_memberships(
            &state.db,
            client_id,
            &user_id_str,
        )
        .await?
        .map(|rows| {
            rows.into_iter()
                .map(|row| UserinfoMembership {
                    org_id: row.org_user_id,
                    role: row.role.as_str(),
                    name: row.name,
                })
                .collect()
        })
    } else {
        None
    };
    Ok(Json(UserinfoResponse {
        sub: user.id.to_string(),
        email: Some(user.email),
        email_verified: Some(user.email_verified),
        name: user.display_name,
        picture: user.avatar_url,
        roles,
        groups,
        permissions,
        org_memberships,
    }))
}

#[derive(Deserialize)]
pub struct DirectoryRequest {
    checks: Vec<crate::services::organization_directory::Check>,
    #[serde(default, deserialize_with = "directory_list")]
    people: Option<Vec<String>>,
    #[serde(default, deserialize_with = "directory_list")]
    service_accounts: Option<Vec<crate::services::organization_directory::Check>>,
}

impl DirectoryRequest {
    /// An application may ask about the accounts of its own organizations,
    /// which it already sees in UserInfo, without platform approval.
    fn asks_only_own_service_accounts(
        &self,
        client: &crate::models::oauth_client::OauthClient,
    ) -> bool {
        self.checks.is_empty()
            && self.people.is_none()
            && self.service_accounts.as_ref().is_some_and(|pairs| {
                pairs.iter().all(|pair| {
                    client.created_by.as_ref() == Some(&pair.organization_id)
                        || client.org_ids.contains(&pair.organization_id)
                })
            })
    }
}

/// A missing list is not asked for. An explicit null is a mistake.
fn directory_list<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Vec<T>>, D::Error> {
    Vec::deserialize(d).map(Some)
}

#[derive(Serialize)]
struct PersonAnswer {
    subject: String,
    active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_disabled_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
struct ServiceAccountAnswer {
    organization_id: String,
    subject: String,
    owned: bool,
}

#[derive(Serialize)]
struct DirectoryAnswer {
    organization_id: String,
    subject: String,
    role: Option<&'static str>,
}

pub(crate) mod client_keys;

pub async fn organization_memberships(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<DirectoryRequest>, JsonRejection>,
) -> Response {
    no_store(directory_response(&state, &headers, body).await)
}

fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

/// Refuse the calling client itself, never the token or person it asks about.
fn invalid_client() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Basic realm=\"NyxID\"")],
        Json(serde_json::json!({"error":"invalid_client"})),
    )
        .into_response()
}

fn error(status: StatusCode, code: &'static str) -> Response {
    (status, Json(serde_json::json!({"error":code}))).into_response()
}

fn unavailable() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable")
}

async fn confidential_client(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<crate::models::oauth_client::OauthClient, Response> {
    let Ok(Some((id, secret))) = parse_basic_client_credentials(headers) else {
        return Err(invalid_client());
    };
    if id.is_empty()
        || secret.is_empty()
        || headers.get_all(header::AUTHORIZATION).iter().count() != 1
    {
        return Err(invalid_client());
    }
    let client = match tokio::time::timeout(
        std::time::Duration::from_secs(3),
        oauth_service::authenticate_client(&state.db, &id, Some(&secret)),
    )
    .await
    {
        Ok(Ok(client)) if client.client_type == "confidential" => client,
        Ok(Ok(_) | Err(AppError::Unauthorized(_))) => return Err(invalid_client()),
        _ => return Err(unavailable()),
    };
    Ok(client)
}

async fn limit_client(state: &AppState, id: &str, bucket: &'static str) -> Result<(), Response> {
    let limiter =
        crate::mw::rate_limit::PerKeyRateLimiter::with_db(state.db.clone(), bucket, 60, 1);
    match limiter.check_shared_with_retry(id).await {
        Ok((true, _)) => {}
        Ok((false, delay)) => {
            let mut response = error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, delay.into());
            return Err(response);
        }
        Err(_) => return Err(unavailable()),
    }
    Ok(())
}

async fn directory_response(
    state: &AppState,
    headers: &HeaderMap,
    body: Result<Json<DirectoryRequest>, JsonRejection>,
) -> Response {
    let invalid = || error(StatusCode::BAD_REQUEST, "invalid_request");
    let client = match confidential_client(state, headers).await {
        Ok(client) => client,
        Err(response) => return response,
    };
    let permitted = client.organization_directory_enabled
        || matches!(&body, Ok(Json(request)) if request.asks_only_own_service_accounts(&client));
    if !permitted {
        return error(StatusCode::FORBIDDEN, "access_denied");
    }
    if let Err(response) = limit_client(state, &client.id, "oauth_organization_memberships").await {
        return response;
    }
    let Ok(Json(DirectoryRequest {
        checks,
        people,
        service_accounts,
    })) = body
    else {
        return invalid();
    };
    let answers = match crate::services::organization_directory::check(
        &state.db,
        &checks,
        people.as_deref().unwrap_or_default(),
        service_accounts.as_deref().unwrap_or_default(),
    )
    .await
    {
        Ok(answers) => answers,
        Err(AppError::BadRequest(_)) => return invalid(),
        Err(_) => return unavailable(),
    };
    let memberships: Vec<_> = checks
        .into_iter()
        .zip(answers.roles)
        .map(|(check, role)| DirectoryAnswer {
            organization_id: check.organization_id,
            subject: check.subject,
            role: role.map(|r| r.as_str()),
        })
        .collect();
    let mut result = serde_json::json!({"memberships":memberships});
    if let Some(people) = people {
        let rows: Vec<_> = people
            .into_iter()
            .map(|subject| {
                let person = answers.active.get(&subject);
                PersonAnswer {
                    active: person.is_some(),
                    last_disabled_at: person.copied().flatten(),
                    subject,
                }
            })
            .collect();
        result["people"] = serde_json::json!(rows);
    }
    if let Some(asked) = service_accounts {
        let rows: Vec<_> = asked
            .into_iter()
            .zip(answers.owned)
            .map(|(check, owned)| ServiceAccountAnswer {
                organization_id: check.organization_id,
                subject: check.subject,
                owned,
            })
            .collect();
        result["service_accounts"] = serde_json::json!(rows);
    }
    Json(result).into_response()
}

/// A read that failed says nothing about the token. "Inactive" would sign its owner out.
fn is_unanswered(error: &AppError) -> bool {
    matches!(
        error,
        AppError::DatabaseError(_) | AppError::OAuthAuthorityUnavailable | AppError::Internal(_)
    )
}

/// POST /oauth/introspect
///
/// RFC 7662 Token Introspection. Authenticates the calling client before
/// returning token metadata, with HTTP Basic or the form. A caller without valid
/// client credentials gets 401 `invalid_client`, which says nothing about the token.
pub async fn introspect(
    State(state): State<AppState>,
    address: Option<axum::Extension<IssuerAddress>>,
    headers: HeaderMap,
    Form(body): Form<IntrospectRequest>,
) -> Response {
    let state = follow_issuer_address(state, address);
    let inactive = IntrospectResponse {
        principal: None,
        active: false,
        aud: None,
        scope: None,
        resource: None,
        client_id: None,
        username: None,
        name: None,
        token_type: None,
        exp: None,
        iat: None,
        sub: None,
        iss: None,
        jti: None,
        roles: None,
        groups: None,
        permissions: None,
    };

    // Authenticate the calling client (RFC 7662 requirement)
    let Ok(basic) = parse_basic_client_credentials(&headers) else {
        return invalid_client();
    };
    let (caller_client_id, client_secret) =
        match client_credentials_from_basic_or_params(basic, body.client_id, body.client_secret) {
            Some((id, secret)) if !id.is_empty() => (id, secret),
            _ => return invalid_client(),
        };
    let caller_client_id = caller_client_id.as_str();

    let client = match oauth_service::authenticate_client(
        &state.db,
        caller_client_id,
        client_secret.as_ref().map(|s| s.as_str()),
    )
    .await
    {
        Ok(client) => client,
        Err(AppError::DatabaseError(_) | AppError::OAuthAuthorityUnavailable) => {
            return AppError::OAuthAuthorityUnavailable.into_response();
        }
        Err(AppError::Internal(_)) => {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        Err(_) => return invalid_client(),
    };

    if crate::services::assistant_workspaces::is_profile(&body.token) {
        let answer =
            crate::services::assistant_workspaces::introspect(&state, &client, &body.token).await;
        let response = match answer {
            Ok(Some(person)) if person.authorization_details.is_some() => {
                use crate::services::assistant_workspaces::{Confirmation, setup::requests};
                let mut reply = serde_json::json!({
                    "active":true,"sub":person.sub,"client_id":person.client_id,
                    "token_type":person.token_type,"exp":person.exp,"iat":person.iat,
                    "authorization_details":person.authorization_details
                });
                if matches!(
                    person.authorization_details,
                    Some([Confirmation::Request(_)])
                ) {
                    match requests::roles(&state, &person.sub).await {
                        Ok(roles) => reply["roles"] = serde_json::json!(roles),
                        Err(_) => return AppError::OAuthAuthorityUnavailable.into_response(),
                    }
                }
                Json(reply).into_response()
            }
            Ok(Some(person)) => Json(IntrospectResponse {
                active: true,
                sub: Some(person.sub),
                name: person.name,
                roles: person.roles.map(Vec::from),
                client_id: Some(person.client_id),
                token_type: Some(person.token_type),
                exp: Some(person.exp),
                iat: Some(person.iat),
                ..inactive
            })
            .into_response(),
            Ok(None) => Json(inactive).into_response(),
            Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        };
        return crate::mw::browser_cookies::private_response(response);
    }

    if body.token_type_hint.as_deref() == Some("resource_request") {
        let Some(service_id) = body.service_id.as_deref() else {
            return Json(inactive).into_response();
        };
        let Ok(descriptor) = body.resource_request.descriptor() else {
            return Json(inactive).into_response();
        };
        return match crate::services::resource_request_proof::introspect(
            &state,
            &client,
            service_id,
            &body.token,
            descriptor,
        )
        .await
        {
            Ok(evidence) => Json(evidence).into_response(),
            Err(AppError::DatabaseError(_) | AppError::Internal(_) | AppError::OrgQueryTimeout) => {
                StatusCode::SERVICE_UNAVAILABLE.into_response()
            }
            Err(_) => Json(inactive).into_response(),
        };
    }

    if body.token.starts_with("nyx_") || body.token.starts_with("nyxid_ag_") {
        let Some(service_id) = body.service_id.as_deref() else {
            return Json(inactive).into_response();
        };
        let evidence = match crate::services::agent_key_introspection::introspect(
            &state.db,
            &client,
            service_id,
            &body.token,
        )
        .await
        {
            Ok(evidence) => evidence,
            Err(AppError::Unauthorized(_)) => return Json(inactive).into_response(),
            Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        };
        return Json(IntrospectResponse {
            active: true,
            principal: evidence.principal,
            aud: Some(evidence.service_id),
            sub: Some(evidence.subject),
            token_type: Some("api_key".into()),
            scope: Some(evidence.scope),
            exp: evidence.expires_at.map(|date| date.timestamp()),
            iat: Some(evidence.created_at.timestamp()),
            jti: Some(evidence.key_id),
            permissions: Some(evidence.permissions),
            iss: Some(
                state
                    .config
                    .token_issuer("oauth_client", &client.id, client.token_issuer.as_deref())
                    .to_owned(),
            ),
            ..inactive
        })
        .into_response();
    }

    // Broker-binding introspection: detect via the explicit token_type_hint
    // or the `bnd_` prefix as a defensive fallback. Same routing precedence
    // as /oauth/revoke's binding-revoke branch.
    let is_broker_binding = body
        .token_type_hint
        .as_deref()
        .map(|hint| hint == oauth_broker_service::BROKER_SUBJECT_TOKEN_TYPE)
        .unwrap_or(false)
        || body
            .token
            .starts_with(crate::models::oauth_broker_binding::BINDING_ID_PREFIX);

    if is_broker_binding {
        let binding = match oauth_broker_service::get_binding_for_client(
            &state.db,
            caller_client_id,
            &body.token,
        )
        .await
        {
            Ok(binding) if !binding.revoked => binding,
            Err(error) if is_unanswered(&error) => {
                return AppError::OAuthAuthorityUnavailable.into_response();
            }
            _ => return Json(inactive).into_response(),
        };

        return Json(IntrospectResponse {
            active: true,
            principal: None,
            aud: None,
            scope: Some(binding.scopes.join(" ")),
            resource: None,
            client_id: Some(binding.client_id),
            username: None,
            name: None,
            token_type: Some("broker_binding".to_string()),
            exp: None,
            iat: Some(binding.created_at.timestamp()),
            sub: Some(binding.user_id),
            iss: None,
            jti: None,
            roles: None,
            groups: None,
            permissions: None,
        })
        .into_response();
    }

    // Try to verify the token
    let claims = match crate::crypto::jwt::verify_token(&state.jwt_keys, &state.config, &body.token)
    {
        Ok(c) => c,
        Err(_) => return Json(inactive).into_response(),
    };

    if !matches!(claims.token_type.as_str(), "access" | "refresh") {
        return Json(inactive).into_response();
    }
    let route_class = if claims.token_type == "refresh" {
        "refresh"
    } else {
        "access"
    };
    match crate::services::oauth_token_authority_service::validate_claims_for_route(
        &state.db,
        &claims,
        route_class,
    )
    .await
    {
        Ok(()) => {}
        Err(error @ AppError::OAuthAuthorityUnavailable) => return error.into_response(),
        Err(_) => return Json(inactive).into_response(),
    }

    // For refresh tokens, check if revoked in the database
    if claims.token_type == "refresh" {
        let stored = state
            .db
            .collection::<crate::models::refresh_token::RefreshToken>(
                crate::models::refresh_token::COLLECTION_NAME,
            )
            .find_one(doc! { "jti": &claims.jti })
            .await;

        match stored {
            Ok(Some(rt))
                if !rt.revoked && rt.user_id == claims.sub && rt.expires_at > Utc::now() =>
            {
                match consent_service::validate_protected_reference_for_route(
                    &state.db,
                    &rt.user_id,
                    &rt.client_id,
                    rt.scope
                        .as_deref()
                        .unwrap_or(crate::services::token_service::FIRST_PARTY_ACCESS_SCOPES),
                    rt.protected_consent.as_ref(),
                    "refresh",
                )
                .await
                {
                    Ok(_) => {}
                    Err(error @ AppError::OAuthAuthorityUnavailable) => {
                        return error.into_response();
                    }
                    Err(_) => return Json(inactive).into_response(),
                }
            }
            Err(_) => return AppError::OAuthAuthorityUnavailable.into_response(),
            _ => return Json(inactive).into_response(),
        }
    }

    if claims.sa == Some(true) {
        match crate::services::service_account_service::validate_access_token(&state.db, &claims)
            .await
        {
            Ok(_) => {}
            Err(error) if is_unanswered(&error) => {
                return AppError::OAuthAuthorityUnavailable.into_response();
            }
            Err(_) => return Json(inactive).into_response(),
        }
    }

    let user = state
        .db
        .collection::<User>(USERS)
        .find_one(doc! { "_id": &claims.sub })
        .await
        .ok()
        .flatten();
    let shown = claims.scope.split_whitespace().any(|s| s == "profile");
    let (username, name) = match user {
        Some(user) => {
            let name = user.display_name.filter(|n| shown && !n.trim().is_empty());
            (Some(user.email), name)
        }
        None => (None, None),
    };

    // Always resolve RBAC from database rather than relying on JWT claims.
    // This ensures introspection returns correct roles/permissions even when
    // the access token was issued without them (e.g., after token refresh
    // with a scope that didn't include "roles").
    let rbac = match crate::services::rbac_helpers::resolve_user_rbac(&state.db, &claims.sub).await
    {
        Ok(rbac) => rbac,
        Err(_) => return AppError::OAuthAuthorityUnavailable.into_response(),
    };

    let creator_permissions =
        match crate::services::nyxbot_gateway_service::creator_gateway_permissions(
            &state.db, &claims, &client,
        )
        .await
        {
            Ok(permissions) => permissions,
            Err(error) => return error.into_response(),
        };
    let mut permissions = rbac.permissions;
    permissions.extend(
        creator_permissions
            .iter()
            .map(|permission| (*permission).to_owned()),
    );
    let mut seen = std::collections::HashSet::new();
    permissions.retain(|permission| seen.insert(permission.clone()));

    Json(IntrospectResponse {
        active: true,
        principal: None,
        aud: None,
        scope: Some(claims.scope),
        resource: response_resources(claims.resources.unwrap_or_default()),
        client_id: None,
        username,
        name,
        token_type: Some(claims.token_type),
        exp: Some(claims.exp),
        iat: Some(claims.iat),
        sub: Some(claims.sub),
        iss: Some(claims.iss),
        jti: Some(claims.jti),
        roles: Some(rbac.role_slugs),
        groups: Some(rbac.group_slugs),
        permissions: Some(permissions),
    })
    .into_response()
}

/// GET /oauth/bindings?external_subject_*=...
///
/// Reverse lookup of bindings by external_subject for a client. Auth via
/// client_credentials in Authorization: Basic or query params. Returns
/// only the caller's own active bindings.
pub async fn list_bindings_by_external_subject(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ListBindingsByExternalSubjectQuery>,
) -> AppResult<Json<ListBindingsResponse>> {
    let empty = || {
        Json(ListBindingsResponse {
            bindings: Vec::new(),
        })
    };
    let basic = parse_basic_client_credentials(&headers).ok().flatten();
    let (client_id, client_secret) = match (basic, query.client_id, query.client_secret) {
        (Some((id, _)), Some(query_id), _) if query_id != id => return Ok(empty()),
        (Some((id, secret)), _, _) => (id, secret),
        (None, Some(id), Some(secret)) => (id, secret),
        _ => return Ok(empty()),
    };

    match oauth_service::authenticate_client(&state.db, &client_id, Some(&client_secret)).await {
        Ok(client) if client.client_type == "confidential" => {}
        Ok(_) | Err(AppError::Unauthorized(_)) | Err(AppError::AuthenticationFailed(_)) => {
            return Ok(empty());
        }
        Err(error) => return Err(error),
    };

    let external_subject = validate_external_subject_params(
        query.external_subject_platform.as_deref(),
        query.external_subject_tenant.as_deref(),
        query.external_subject_external_user_id.as_deref(),
    )?;
    let Some(external_subject) = external_subject else {
        return Err(AppError::BadRequest(
            "external_subject_platform and external_subject_external_user_id are required"
                .to_string(),
        ));
    };

    let bindings = oauth_broker_service::find_active_bindings_by_external_subject(
        &state.db,
        &client_id,
        &external_subject.platform,
        external_subject.tenant.as_deref(),
        &external_subject.external_user_id,
    )
    .await?;

    let summaries = bindings
        .into_iter()
        .map(|binding| BindingSummary {
            binding_hash: binding.id,
            client_id: binding.client_id,
            external_subject_ref: binding.external_subject,
            scopes: binding.scopes,
            created_at: binding.created_at.to_rfc3339(),
            last_used_at: binding.last_used_at.map(|t| t.to_rfc3339()),
            revoked: binding.revoked,
        })
        .collect();

    Ok(Json(ListBindingsResponse {
        bindings: summaries,
    }))
}

/// GET /oauth/bindings/{binding_id}
///
/// Returns metadata for an OAuth broker binding to its owning client.
/// Authenticated via client_credentials in either Authorization: Basic
/// or query params (?client_id=&client_secret=).
pub async fn get_binding(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(raw_binding_id): axum::extract::Path<String>,
    Query(query): Query<GetBindingQuery>,
) -> AppResult<Json<GetBindingResponse>> {
    let not_found = || AppError::NotFound("binding not found".to_string());
    let basic = parse_basic_client_credentials(&headers).map_err(|_| not_found())?;
    let (client_id, client_secret) = match client_credentials_from_basic_or_params(
        basic,
        query.client_id,
        query.client_secret,
    ) {
        Some(credentials) => credentials,
        None => return Err(not_found()),
    };

    if oauth_service::authenticate_client(
        &state.db,
        &client_id,
        client_secret.as_ref().map(|s| s.as_str()),
    )
    .await
    .is_err()
    {
        return Err(not_found());
    }

    let binding =
        oauth_broker_service::get_binding_for_client(&state.db, &client_id, &raw_binding_id)
            .await?;

    Ok(Json(GetBindingResponse {
        binding_id: raw_binding_id,
        client_id: binding.client_id,
        nyx_subject: binding.user_id,
        external_subject_ref: binding.external_subject,
        scopes: binding.scopes,
        created_at: binding.created_at.to_rfc3339(),
        last_used_at: binding.last_used_at.map(|t| t.to_rfc3339()),
        revoked: binding.revoked,
    }))
}

/// DELETE /oauth/bindings/{binding_id}
///
/// Client-initiated binding revocation aligned with the contract
/// proposed on issue #549. Authenticated via client_credentials in
/// Authorization: Basic or query params. Missing, already-revoked, and
/// ownership-mismatched bindings return 204, like a successful revoke
/// (no enumeration leak).
/// `/oauth/revoke` (RFC 7009) remains the standards-track alternative.
/// Mutation storage failures propagate. This endpoint is the REST-style alias.
pub async fn delete_binding(
    AuditIp(ip): AuditIp,
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(raw_binding_id): axum::extract::Path<String>,
    Query(query): Query<GetBindingQuery>,
) -> AppResult<StatusCode> {
    let basic = parse_basic_client_credentials(&headers).ok().flatten();
    let (client_id, client_secret) = match client_credentials_from_basic_or_params(
        basic,
        query.client_id,
        query.client_secret,
    ) {
        Some(credentials) => credentials,
        None => return Ok(StatusCode::NO_CONTENT),
    };

    if oauth_service::authenticate_client(
        &state.db,
        &client_id,
        client_secret.as_ref().map(|s| s.as_str()),
    )
    .await
    .is_err()
    {
        return Ok(StatusCode::NO_CONTENT);
    }

    oauth_broker_service::revoke_binding_by_client_as(
        &state.db,
        &client_id,
        &raw_binding_id,
        "client_revoked",
        ip.as_deref(),
        crate::handlers::admin_helpers::extract_user_agent(&headers).as_deref(),
    )
    .await?;

    Ok(StatusCode::NO_CONTENT)
}

/// POST /oauth/revoke
///
/// RFC 7009 Token Revocation. Authenticates the calling client before
/// revoking the token. Unknown/revoked tokens return 200; broker-binding mutation failures propagate.
pub async fn revoke(
    AuditIp(ip): AuditIp,
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(body): Form<RevokeRequest>,
) -> AppResult<StatusCode> {
    // Authenticate the calling client (RFC 7009 requirement).
    // Per the spec, always return 200 even if authentication fails.
    let basic = parse_basic_client_credentials(&headers).ok().flatten();
    let (caller_client_id, client_secret) =
        match client_credentials_from_basic_or_params(basic, body.client_id, body.client_secret) {
            Some((id, secret)) if !id.is_empty() => (id, secret),
            _ => return Ok(StatusCode::OK),
        };

    let revoking_sa = match oauth_service::authenticate_client(
        &state.db,
        &caller_client_id,
        client_secret.as_ref().map(|s| s.as_str()),
    )
    .await
    {
        Ok(_) => None,
        Err(AppError::Unauthorized(_)) | Err(AppError::AuthenticationFailed(_)) => {
            let Some(secret) = client_secret.as_deref() else {
                return Ok(StatusCode::OK);
            };
            match service_account_service::authenticate_client(&state.db, &caller_client_id, secret)
                .await
            {
                Ok(sa) => Some(sa),
                Err(AppError::Unauthorized(_)) | Err(AppError::AuthenticationFailed(_)) => {
                    return Ok(StatusCode::OK);
                }
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
    };

    // Broker-binding revocation: detect via the explicit token_type_hint or
    // the `bnd_` prefix as a defensive fallback. RFC 7009 §2.1 makes the
    // hint optional, but standardising on the URN keeps the wire shape
    // aligned with the issued token type.
    let is_broker_binding = body
        .token_type_hint
        .as_deref()
        .map(|hint| hint == oauth_broker_service::BROKER_SUBJECT_TOKEN_TYPE)
        .unwrap_or(false)
        || body
            .token
            .starts_with(crate::models::oauth_broker_binding::BINDING_ID_PREFIX);

    if is_broker_binding {
        if revoking_sa.is_some() {
            return Ok(StatusCode::OK);
        }
        oauth_broker_service::revoke_binding_by_client_as(
            &state.db,
            &caller_client_id,
            &body.token,
            "client_revoked",
            ip.as_deref(),
            crate::handlers::admin_helpers::extract_user_agent(&headers).as_deref(),
        )
        .await?;

        // RFC 7009: always return 200 regardless of whether the token was
        // valid, owned by this client, or already revoked.
        return Ok(StatusCode::OK);
    }

    // Try to decode to get JTI for revocation
    let claims = match crate::crypto::jwt::verify_token(&state.jwt_keys, &state.config, &body.token)
    {
        Ok(c) => c,
        // Per RFC 7009, return 200 even if the token is invalid
        Err(_) => return Ok(StatusCode::OK),
    };

    if let Some(sa) = revoking_sa {
        if claims.sa == Some(true) && claims.sub == sa.id {
            state
                .db
                .collection::<crate::models::service_account_token::ServiceAccountToken>(
                    crate::models::service_account_token::COLLECTION_NAME,
                )
                .update_one(
                    doc! {"jti":&claims.jti,"service_account_id":&sa.id,"revoked":false},
                    doc! {"$set":{"revoked":true}},
                )
                .await?;
        }
        return Ok(StatusCode::OK);
    }

    if claims.token_type == "refresh" {
        // Revoke the refresh token in the database
        state
            .db
            .collection::<crate::models::refresh_token::RefreshToken>(
                crate::models::refresh_token::COLLECTION_NAME,
            )
            .update_one(
                doc! { "jti": &claims.jti, "client_id": &caller_client_id, "revoked": false },
                doc! { "$set": { "revoked": true } },
            )
            .await?;
        return Ok(StatusCode::OK);
    }

    // For service account tokens, revoke via the SA tokens collection
    if claims.sa == Some(true) {
        // SA client authority is managed by its own token lifecycle routes.
        // An ordinary OAuth client cannot revoke another credential class.
        return Ok(StatusCode::OK);
    }

    if claims.delegated == Some(true)
        && crate::services::catalog_delegation_service::scope_has_catalog_read(&claims.scope)
    {
        let _ = crate::services::catalog_delegation_service::revoke_for_client(
            &state.db,
            &claims.jti,
            &caller_client_id,
        )
        .await;
        return Ok(StatusCode::OK);
    }

    // Access tokens are JWTs -- they cannot be directly revoked without a blacklist.
    // Per RFC 7009, the server SHOULD revoke the token if possible. Since access tokens
    // are short-lived and stateless, we simply return 200.

    Ok(StatusCode::OK)
}

// --- Dynamic Client Registration (RFC 7591) ---

#[derive(Debug, Deserialize)]
pub struct RegisterClientRequest {
    // DCR assigns a UUID. Only the reserved namespace needs explicit rejection.
    pub client_id: Option<serde_json::Value>,
    pub client_name: Option<String>,
    pub redirect_uris: Option<Vec<String>>,
    // The response advertises the effective supported grant/response types.
    pub grant_types: Option<Vec<String>>,
    pub response_types: Option<Vec<String>>,
    pub token_endpoint_auth_method: Option<String>,
    pub scope: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RegisterClientResponse {
    pub client_id: String,
    pub client_name: String,
    pub redirect_uris: Vec<String>,
    pub grant_types: Vec<String>,
    pub response_types: Vec<String>,
    pub token_endpoint_auth_method: String,
    pub scope: String,
    pub client_id_issued_at: i64,
}

/// POST /oauth/register
///
/// RFC 7591 Dynamic Client Registration. MCP clients (Cursor, Claude Code, etc.)
/// call this endpoint to register themselves before starting the OAuth flow.
/// Only public clients (PKCE-based, no secret) are created via this endpoint.
// TODO(telemetry): dynamic registration has no user_id. RFC 7591 DCR is an
// unauthenticated endpoint, so there is no `AuthUser` from which to derive a
// distinct_id. `OauthClientRegistered` is emitted from the authenticated
// developer_apps path only.
pub async fn register_client(
    State(state): State<AppState>,
    payload: Result<Json<RegisterClientRequest>, JsonRejection>,
) -> Response {
    let body = match payload {
        Ok(Json(body))
            if body
                .client_id
                .as_ref()
                .and_then(|v| v.as_str())
                .is_some_and(crate::services::assistant_workspaces::reserved) =>
        {
            return oauth_error_response(AppError::BadRequest("Invalid client identifier".into()));
        }
        Ok(Json(body)) => body,
        Err(rejection) => {
            let (status, reason, description) =
                if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    (
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "body_too_large",
                        "Registration body is too large",
                    )
                } else {
                    (
                        StatusCode::BAD_REQUEST,
                        "invalid_json",
                        "Expected a JSON registration object",
                    )
                };
            tracing::info!(target: "nyxid::oauth::dcr", outcome = "rejected", reason, "Dynamic client registration");
            return DcrError {
                authority_unavailable: false,
                status,
                error: "invalid_client_metadata",
                description,
                reason,
            }
            .into_response();
        }
    };
    let diagnostics = DcrDiagnostics::new(&body);
    match register_client_inner(&state, body).await {
        Ok((status, Json(response))) => {
            diagnostics.log(
                "registered",
                "accepted",
                Some(&response.client_id),
                Some(&response.scope),
            );
            (status, Json(response)).into_response()
        }
        Err(error) => {
            diagnostics.log("rejected", error.reason, None, None);
            error.into_response()
        }
    }
}

#[derive(Debug)]
struct DcrError {
    authority_unavailable: bool,
    status: StatusCode,
    error: &'static str,
    description: &'static str,
    reason: &'static str,
}

impl DcrError {
    fn metadata(reason: &'static str, description: &'static str) -> Self {
        Self {
            authority_unavailable: false,
            status: StatusCode::BAD_REQUEST,
            error: "invalid_client_metadata",
            description,
            reason,
        }
    }

    fn redirect() -> Self {
        Self {
            authority_unavailable: false,
            status: StatusCode::BAD_REQUEST,
            error: "invalid_redirect_uri",
            description: "Invalid redirect URI metadata (maximum 16 URIs, 2048 bytes each)",
            reason: "invalid_redirect_uri",
        }
    }
}

impl From<AppError> for DcrError {
    fn from(error: AppError) -> Self {
        if matches!(error, AppError::OAuthAuthorityUnavailable) {
            return Self {
                authority_unavailable: true,
                status: StatusCode::SERVICE_UNAVAILABLE,
                error: "temporarily_unavailable",
                description: "OAuth authority temporarily unavailable",
                reason: "oauth_authority_unavailable",
            };
        }
        Self {
            authority_unavailable: false,
            status: StatusCode::INTERNAL_SERVER_ERROR,
            error: "server_error",
            description: "An internal error occurred",
            reason: "internal_error",
        }
    }
}

impl IntoResponse for DcrError {
    fn into_response(self) -> Response {
        if self.authority_unavailable {
            return oauth_error_response(AppError::OAuthAuthorityUnavailable);
        }
        (
            self.status,
            Json(serde_json::json!({
                "error": self.error, "error_description": self.description,
            })),
        )
            .into_response()
    }
}

// Only bounded, sanitized metadata belongs in registration outcome logs.
struct DcrDiagnostics {
    client_name: String,
    requested_auth_method: &'static str,
    requested_scope_count: usize,
    dropped_unknown_scope_count: usize,
    dropped_unknown_scope_sample: Vec<String>,
    redirect_uri_count: usize,
    redirect_hosts: Vec<String>,
    grant_types: Vec<&'static str>,
    response_types: Vec<&'static str>,
}

impl DcrDiagnostics {
    fn log(
        &self,
        outcome: &'static str,
        reason: &'static str,
        client_id: Option<&str>,
        effective_scope: Option<&str>,
    ) {
        let scope_provenance = effective_scope.map(|_| {
            if self.requested_scope_count == self.dropped_unknown_scope_count {
                "defaulted"
            } else {
                "explicit"
            }
        });
        tracing::info!(target: "nyxid::oauth::dcr", outcome, reason, client_id, effective_scope,
            client_name = %self.client_name, scope_provenance, effective_auth_method = "none", requested_auth_method = self.requested_auth_method,
            requested_scope_count = self.requested_scope_count, dropped_unknown_scope_count = self.dropped_unknown_scope_count,
            dropped_unknown_scope_sample = ?self.dropped_unknown_scope_sample,
            redirect_uri_count = self.redirect_uri_count, redirect_hosts = ?self.redirect_hosts,
            grant_types = ?self.grant_types, response_types = ?self.response_types,
            "Dynamic client registration");
    }

    fn new(body: &RegisterClientRequest) -> Self {
        let requested_auth_method = match body.token_endpoint_auth_method.as_deref() {
            None => "absent",
            Some("none") => "none",
            Some("client_secret_basic") => "client_secret_basic",
            Some("client_secret_post") => "client_secret_post",
            Some(_) => "other",
        };
        let mut requested_scope_count = 0;
        let mut dropped_unknown_scope_count = 0;
        let mut dropped_unknown_scope_sample = Vec::new();
        for scope in body.scope.as_deref().unwrap_or_default().split_whitespace() {
            requested_scope_count += 1;
            if !oauth_client_service::KNOWN_OIDC_SCOPES.contains(&scope) {
                dropped_unknown_scope_count += 1;
                if dropped_unknown_scope_sample.len() < 8 {
                    dropped_unknown_scope_sample.push(
                        scope
                            .chars()
                            .take(32)
                            .map(|c| {
                                if c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '_' | '-') {
                                    c
                                } else {
                                    '?'
                                }
                            })
                            .collect(),
                    );
                }
            }
        }
        let redirects = body.redirect_uris.as_deref().unwrap_or_default();
        let redirect_hosts = redirects
            .iter()
            .take(8)
            .map(|raw| {
                if raw.len() > 2048 {
                    return "oversized".to_string();
                }
                let Ok(uri) = url::Url::parse(raw.trim()) else {
                    return "invalid".to_string();
                };
                let origin = if matches!(uri.scheme(), "http" | "https") {
                    uri.origin().ascii_serialization()
                } else {
                    format!("{}:", uri.scheme())
                };
                origin.chars().take(128).collect()
            })
            .collect();
        let client_name = body
            .client_name
            .as_deref()
            .unwrap_or("Dynamic MCP Client")
            .chars()
            .take(128)
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-') {
                    c
                } else {
                    '?'
                }
            })
            .collect();
        Self {
            client_name,
            requested_auth_method,
            requested_scope_count,
            dropped_unknown_scope_count,
            dropped_unknown_scope_sample,
            redirect_uri_count: redirects.len(),
            redirect_hosts,
            grant_types: body
                .grant_types
                .iter()
                .flatten()
                .take(8)
                .map(|value| match value.as_str() {
                    "authorization_code" => "authorization_code",
                    "refresh_token" => "refresh_token",
                    _ => "other",
                })
                .collect(),
            response_types: body
                .response_types
                .iter()
                .flatten()
                .take(8)
                .map(|value| match value.as_str() {
                    "code" => "code",
                    _ => "other",
                })
                .collect(),
        }
    }
}

async fn register_client_inner(
    state: &AppState,
    body: RegisterClientRequest,
) -> Result<(StatusCode, Json<RegisterClientResponse>), DcrError> {
    if !matches!(
        body.token_endpoint_auth_method.as_deref(),
        None | Some("none" | "client_secret_basic" | "client_secret_post")
    ) {
        return Err(DcrError::metadata(
            "unsupported_auth_method",
            "Unsupported token endpoint authentication method",
        ));
    }
    let client_name = body
        .client_name
        .unwrap_or_else(|| "Dynamic MCP Client".to_string());
    if client_name.len() > 256 {
        return Err(DcrError::metadata(
            "client_name_too_large",
            "Client name exceeds 256 bytes",
        ));
    }
    let redirect_uris = body.redirect_uris.unwrap_or_default();
    if redirect_uris.len() > 16 || redirect_uris.iter().any(|uri| uri.len() > 2048) {
        return Err(DcrError::redirect());
    }
    let redirect_uris = if redirect_uris.is_empty() {
        redirect_uris
    } else {
        oauth_client_service::validate_redirect_uris(&redirect_uris)
            .map_err(|_| DcrError::redirect())?
    };
    let (allowed_scopes, scope_provenance) =
        oauth_client_service::resolve_dcr_allowed_scopes(body.scope.as_deref()).map_err(|_| {
            DcrError::metadata(
                "scope_too_large",
                "At most 64 scope tokens of 256 bytes each are allowed",
            )
        })?;
    if allowed_scopes
        .split_whitespace()
        .any(|scope| scope == oauth_broker_service::BROKER_BINDING_SCOPE)
        && state.broker_require_admin_capability().await?
    {
        return Err(DcrError::metadata(
            "broker_scope_requires_admin",
            "Broker capability must be provisioned by a platform admin",
        ));
    }
    // DCR is public-only even when the request proposes a confidential method.
    // Empty delegation scopes and disabled broker capability retain admin gates.
    let (client, _secret) = oauth_client_service::create_client_with_id(
        &state.db,
        &uuid::Uuid::new_v4().to_string(),
        &client_name,
        &redirect_uris,
        "public",
        "dynamic_registration",
        "",
        &allowed_scopes,
        scope_provenance,
        false,
        None,
        None,
        &[],
        None,
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(RegisterClientResponse {
            client_id: client.id,
            client_name: client.client_name,
            redirect_uris: client.redirect_uris,
            grant_types: vec![
                "authorization_code".to_string(),
                "refresh_token".to_string(),
            ],
            response_types: vec!["code".to_string()],
            token_endpoint_auth_method: "none".to_string(),
            scope: client.allowed_scopes,
            client_id_issued_at: client.created_at.timestamp(),
        }),
    ))
}

#[cfg(test)]
mod wire_decoding_tests {
    //! Regression tests for #1115: the consent decision form and RFC 8707
    //! `resource` parameters arrive as repeated urlencoded keys
    //! (`allowed_service_ids=a&allowed_service_ids=b`). axum's built-in
    //! serde_urlencoded extractors reject repeated keys targeting `Vec`
    //! fields; these tests decode real wire bodies through the axum-extra
    //! extractors actually mounted on the handlers.
    use super::*;
    use axum::extract::{FromRequest, FromRequestParts};

    fn form_request(body: &str) -> axum::http::Request<axum::body::Body> {
        axum::http::Request::builder()
            .method("POST")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap()
    }

    #[tokio::test]
    async fn consent_decision_form_decodes_single_and_repeated_service_ids() {
        // Single selected service: the exact production failure in #1115.
        let single = "response_type=code&client_id=c1&redirect_uri=http%3A%2F%2Flocalhost%2Fcb\
             &decision=allow&allow_all_services=false\
             &allowed_service_ids=a64de078-f99f-4583-aeb0-040dc584d142";
        let Form(form) = Form::<ConsentDecisionForm>::from_request(form_request(single), &())
            .await
            .expect("single allowed_service_ids value must decode");
        assert_eq!(
            form.allowed_service_ids,
            vec!["a64de078-f99f-4583-aeb0-040dc584d142".to_string()]
        );
        assert!(!form.allow_all_services);

        let repeated = "response_type=code&client_id=c1&redirect_uri=http%3A%2F%2Flocalhost%2Fcb\
             &decision=allow&allow_all_services=false\
             &allowed_service_ids=svc-1&allowed_service_ids=svc-2\
             &resource=https%3A%2F%2Fnyx.example%2Fapi%2Fv1%2Fproxy%2Fs%2Fopenai\
             &resource=https%3A%2F%2Fnyx.example%2Fapi%2Fv1%2Fproxy%2Fs%2Fanthropic";
        let Form(form) = Form::<ConsentDecisionForm>::from_request(form_request(repeated), &())
            .await
            .expect("repeated allowed_service_ids and resource values must decode");
        assert_eq!(form.allowed_service_ids, vec!["svc-1", "svc-2"]);
        assert_eq!(form.resource.len(), 2);
    }

    #[tokio::test]
    async fn consent_decision_rejects_unenforced_read_only_choices_from_stale_pages() {
        for choice in ["none", "selected", "unknown"] {
            let body = format!(
                "response_type=code&client_id=c1&redirect_uri=http%3A%2F%2Flocalhost%2Fcb&decision=allow&write_access={choice}"
            );
            let Form(form) = Form::<ConsentDecisionForm>::from_request(form_request(&body), &())
                .await
                .unwrap();
            assert!(super::validate_consent_write_access(form.write_access.as_deref()).is_err());
        }
        assert!(super::validate_consent_write_access(None).is_ok());
        assert!(super::validate_consent_write_access(Some("all")).is_ok());
    }

    #[tokio::test]
    async fn consent_decision_form_defaults_absent_vec_fields_to_empty() {
        let body = "response_type=code&client_id=c1&redirect_uri=http%3A%2F%2Flocalhost%2Fcb\
             &decision=allow&allow_all_services=true";
        let Form(form) = Form::<ConsentDecisionForm>::from_request(form_request(body), &())
            .await
            .expect("absent vec fields must decode to empty");
        assert!(form.allowed_service_ids.is_empty());
        assert!(form.resource.is_empty());
        assert!(form.allow_all_services);
    }

    #[tokio::test]
    async fn authorize_query_decodes_repeated_resource_params() {
        let uri = "/oauth/authorize?response_type=code&client_id=c1\
             &redirect_uri=http%3A%2F%2Flocalhost%2Fcb\
             &resource=https%3A%2F%2Fnyx.example%2Fapi%2Fv1%2Fproxy%2Fs%2Fopenai\
             &resource=https%3A%2F%2Fnyx.example%2Fapi%2Fv1%2Fproxy%2Fs%2Fanthropic";
        let request = axum::http::Request::builder()
            .uri(uri)
            .body(axum::body::Body::empty())
            .unwrap();
        let (mut parts, _) = request.into_parts();
        let Query(query) = Query::<AuthorizeQuery>::from_request_parts(&mut parts, &())
            .await
            .expect("repeated resource query params must decode");
        assert_eq!(query.resource.len(), 2);
        assert_eq!(query.client_id, "c1");
    }

    #[tokio::test]
    async fn token_request_decodes_repeated_resource_and_plain_grants() {
        let with_resource = "grant_type=refresh_token&refresh_token=rt-1\
             &resource=https%3A%2F%2Fnyx.example%2Fapi%2Fv1%2Fproxy%2Fs%2Fopenai\
             &resource=https%3A%2F%2Fnyx.example%2Fapi%2Fv1%2Fproxy%2Fs%2Fanthropic";
        let Form(body) = Form::<TokenRequest>::from_request(form_request(with_resource), &())
            .await
            .expect("repeated resource values must decode");
        assert_eq!(body.resource.len(), 2);

        // Scalar-only token request (standard OAuth client shape) is unchanged.
        let plain = "grant_type=authorization_code&code=abc&client_id=c1\
             &redirect_uri=http%3A%2F%2Flocalhost%2Fcb&code_verifier=ver";
        let Form(body) = Form::<TokenRequest>::from_request(form_request(plain), &())
            .await
            .expect("scalar-only token request must decode");
        assert_eq!(body.grant_type, "authorization_code");
        assert_eq!(body.code.as_ref().map(|code| code.as_str()), Some("abc"));
        assert!(body.resource.is_empty());
    }

    #[tokio::test]
    async fn par_form_decodes_repeated_resource_params() {
        let body = "response_type=code&client_id=c1&client_secret=s1\
             &redirect_uri=http%3A%2F%2Flocalhost%2Fcb\
             &resource=https%3A%2F%2Fnyx.example%2Fapi%2Fv1%2Fproxy%2Fs%2Fopenai\
             &resource=https%3A%2F%2Fnyx.example%2Fapi%2Fv1%2Fproxy%2Fs%2Fanthropic";
        let Form(form) =
            Form::<PushedAuthorizationRequestForm>::from_request(form_request(body), &())
                .await
                .expect("repeated resource values must decode");
        assert_eq!(form.resource.len(), 2);
    }
}

#[cfg(test)]
mod tests {

    #[tokio::test]
    async fn round2_broker_authority_failure_stays_retryable_in_oauth_and_dcr() {
        for response in [
            super::oauth_error_response(crate::errors::AppError::OAuthAuthorityUnavailable),
            super::DcrError::from(crate::errors::AppError::OAuthAuthorityUnavailable)
                .into_response(),
        ] {
            assert_eq!(
                response.status(),
                axum::http::StatusCode::SERVICE_UNAVAILABLE
            );
            assert_eq!(response.headers().get("retry-after").unwrap(), "1");
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["error"], "temporarily_unavailable");
            assert_eq!(
                json["error_code"], 12900,
                "authority uncertainty is not a policy-denial error"
            );
        }
    }
    use super::*;
    use axum::extract::Path;
    use chrono::{Duration, Utc};
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
    use mongodb::bson::doc;
    use serde::Serialize;
    use sha2::{Digest, Sha256};
    use uuid::Uuid;

    use crate::crypto::jwt;
    use crate::models::authorization_code::{AuthorizationCode, COLLECTION_NAME as AUTH_CODES};
    use crate::models::consent::{COLLECTION_NAME as CONSENTS, Consent};
    use crate::models::oauth_broker_binding::{
        COLLECTION_NAME as OAUTH_BROKER_BINDINGS, OauthBrokerBinding, hash_binding_id,
    };
    use crate::models::oauth_client::{COLLECTION_NAME as OAUTH_CLIENTS, OauthClient};
    use crate::models::org_membership::{COLLECTION_NAME as ORG_MEMBERSHIPS, OrgRole};
    use crate::models::refresh_token::{COLLECTION_NAME as REFRESH_TOKENS, RefreshToken};
    use crate::models::ssh_auth_mode::SshAuthMode;
    use crate::models::user::{COLLECTION_NAME as USERS, UserType};
    use crate::services::oauth_broker_record_service;
    use crate::services::oauth_broker_service::BROKER_BINDING_SCOPE;
    use crate::test_utils::{
        connect_test_database, test_app_state, test_app_state_with_config, test_membership,
        test_user, test_user_service,
    };

    #[tokio::test]
    async fn social_exchange_emits_canonical_telemetry_and_one_outer_audit() {
        Box::pin(async {
            let db = crate::test_utils::connect_transaction_test_database("social_exchange_events").await;
            let mut state = test_app_state(db.clone());
            state.config.google_client_id = Some("test-mobile-client".into());
            let (captures, mut received) = tokio::sync::mpsc::channel::<serde_json::Value>(8);
            let app = axum::Router::new().route("/capture/", axum::routing::post(
                move |Json(body): Json<serde_json::Value>| {
                    let captures = captures.clone();
                    async move { captures.send(body).await.unwrap(); StatusCode::OK }
                }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            state.config.telemetry_dsn = Some("phc_test".into());
            state.config.telemetry_host = Some(format!("http://{}", listener.local_addr().unwrap()));
            let server = tokio::spawn(async move {axum::serve(listener, app).await.unwrap()});
            state.telemetry = crate::telemetry::TelemetryClient::from_config(&state.config, Some(db.clone()), state.jobs.analytics.clone());
            state.jwks_cache.seed_google_test_key(state.jwt_keys.decoding.clone()).await;
            let client_id = Uuid::new_v4().to_string();
            insert_public_client(&db, &client_id, "openid email profile").await;
            for mfa in [false, true] {
                let id = Uuid::new_v4().to_string();
                let mut user = test_user(&id, UserType::Person);
                user.mfa_enabled = mfa;
                user.social_provider = Some("google".into());
                user.social_provider_id = Some(id.clone());
                let email = user.email.clone();
                db.collection::<crate::models::user::User>(USERS).insert_one(user).await.unwrap();
                crate::services::analytics_consent_service::set(&db, &id, true).await.unwrap();
                let tele = TelemetryContext {surface: "mobile", client_version: None,
                    analytics_allowed: true, analytics_account: Some(id.clone())};
                let now = Utc::now().timestamp();
                let subject = jsonwebtoken::encode(&jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256),
                    &serde_json::json!({"sub": id, "iss": "https://accounts.google.com",
                        "aud": "test-mobile-client", "iat": now, "exp": now + 300,
                        "email": email, "email_verified": true}), &state.jwt_keys.encoding).unwrap();
                let request = || serde_json::from_value::<TokenRequest>(serde_json::json!({
                    "grant_type": "urn:ietf:params:oauth:grant-type:token-exchange",
                    "client_id": client_id, "subject_token": subject,
                    "subject_token_type": "urn:ietf:params:oauth:token-type:id_token", "provider": "google"
                })).unwrap();
                let response = token_inner(None,&state, &tele, &HeaderMap::new(), request()).await.unwrap().0;
                assert!(!response.access_token.is_empty());
                let event = tokio::time::timeout(std::time::Duration::from_secs(5), received.recv()).await.unwrap().unwrap();
                assert_eq!(event["event"], "auth.token_exchanged");
                assert_eq!(event["distinct_id"], id);
                assert_eq!(event["properties"]["exchange_provider"], "google");
                assert_eq!(event["properties"]["subject_token_type"], "id_token");
                if mfa {
                    let event = tokio::time::timeout(std::time::Duration::from_secs(5), received.recv()).await.unwrap().unwrap();
                    assert_eq!(event["event"], "auth.mobile_mfa_exempted");
                }
                let audits = db.collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME);
                let filter = doc! {"user_id": &id, "event_type": "social_token_exchange"};
                for _ in 0..100 {
                    if audits.count_documents(filter.clone()).await.unwrap() == 1 {break;}
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                assert_eq!(audits.count_documents(doc! {"user_id": &id}).await.unwrap(), 1);
                let audit = audits.find_one(filter).await.unwrap().unwrap();
                let data = audit.get_document("event_data").unwrap();
                assert_eq!(data.get_str("provider").unwrap(), "google");
                assert_eq!(data.get_str("client_id").unwrap(), client_id);
                assert_eq!(data.get_str("mfa").unwrap(), if mfa {"skipped_mobile_rollout"} else {"not_required"});
                assert!(data.get_str("session_id").is_ok());
                // The same successful exchange cannot bypass pre-auth narrowing.
                let pre_auth = token_inner(None,&state, &TelemetryContext::pre_auth(&HeaderMap::new()), &HeaderMap::new(), request()).await.unwrap().0;
                assert!(!pre_auth.access_token.is_empty());
                assert!(tokio::time::timeout(std::time::Duration::from_millis(50), received.recv()).await.is_err());
            }
            server.abort();
            db.drop().await.unwrap();
        }).await;
    }

    #[tokio::test]
    async fn catalog_app_access_ordinary_review_keeps_the_signed_value_without_answers() {
        let f = MachineConsentFixture::new().await;
        let db = &f.state.db;
        consent_service::grant_consent(db, &f.user, &f.client, "openid")
            .await
            .unwrap();
        for previous in ["initial", "generation"] {
            if previous != "initial" {
                db.collection::<bson::Document>(consent_service::REVOCATION_FENCES)
                    .insert_one(
                        doc! {"_id":format!("{}:{}", f.user, f.client), "version": previous},
                    )
                    .await
                    .unwrap();
            }
            let mut old = f.params.clone();
            old.consent_request_fence = Some(previous.into());
            let before = sign_consent_request(&f.state, &f.user, &old, "openid").unwrap();
            let url = build_review_consent_url(
                &f.state,
                &f.user,
                &f.params,
                "App",
                "openid",
                &AppDefaultServiceHints::default(),
            )
            .await
            .unwrap();
            let after = url::Url::parse(&url)
                .unwrap()
                .query_pairs()
                .find(|(key, _)| key == "consent_request")
                .unwrap()
                .1
                .into_owned();
            let signed_value = |raw: &str| {
                verify_consent_request(&f.state, raw, &f.user)
                    .unwrap()
                    .consent_request_fence
            };
            assert_eq!(signed_value(&before).as_deref(), Some(previous));
            assert_eq!(signed_value(&after), signed_value(&before));
        }
    }

    #[tokio::test]
    async fn catalog_app_access_ordinary_review_restarts_when_an_answer_changes() {
        let mut f = MachineConsentFixture::new().await;
        f.params.scope = Some("openid proxy".into());
        let db = &f.state.db;
        let grant = consent_service::grant_consent(db, &f.user, &f.client, "openid")
            .await
            .unwrap();
        let grants = db.collection::<bson::Document>(CONSENTS);
        let legacy = sign_consent_request(&f.state, &f.user, &f.params, "openid").unwrap();
        let mut pending = f.unselected(&f.params).await;
        let at = bson::DateTime::now();
        for allowed in [true, false, true, true] {
            let answer = doc! {
                "catalog_service_id": "row", "allowed": allowed,
                "version": Uuid::new_v4().to_string(), "answered_at": at,
            };
            grants
                .update_one(
                    doc! {"_id": &grant.id},
                    doc! {"$set": {
                        "service_answers": [answer.clone()],
                        "write_version": Uuid::new_v4().to_string(),
                    }},
                )
                .await
                .unwrap();
            for form in [&pending, &legacy] {
                let Err(error) = Box::pin(f.decide(form)).await else {
                    panic!("accepted stale approval");
                };
                assert!(matches!(error, AppError::Conflict(_)));
                assert_eq!(
                    error.to_string(),
                    consent_service::grant_changed().to_string()
                );
            }
            let stored = grants
                .find_one(doc! {"_id":&grant.id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                stored.get_array("service_answers").unwrap(),
                &[bson::Bson::Document(answer)]
            );
            pending = f.unselected(&f.params).await;
        }
        let fence = || consent_service::consent_request_fence(db, &f.user, &f.client);
        let current = fence().await.unwrap();
        assert_eq!(
            Box::pin(f.decide(&pending)).await.unwrap().status(),
            StatusCode::FOUND
        );
        assert_eq!(fence().await.unwrap(), current);
    }

    #[tokio::test]
    async fn domain_alias_consent_ticket_keeps_its_subject_and_dedicated_audience() {
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.jwt_issuer = "https://old.example".into();
        let user = Uuid::new_v4().to_string();
        let params: AuthorizeQuery = serde_json::from_value(serde_json::json!({
            "response_type":"code", "client_id":"client", "redirect_uri":"https://client.example/callback",
            "scope":"openid", "state":Uuid::new_v4().to_string(), "code_challenge":Uuid::new_v4().to_string(),
            "code_challenge_method":"S256"
        })).unwrap();
        let token = sign_consent_request(&state, &user, &params, "openid").unwrap();
        state.config.jwt_issuer = "https://new.example".into();
        assert!(verify_consent_request(&state, &token, &user).is_err());
        state.config.domain_aliases.base_urls = vec!["https://old.example".into()];
        assert_eq!(
            verify_consent_request(&state, &token, &user)
                .unwrap()
                .redirect_uri,
            params.redirect_uri
        );
        assert!(verify_consent_request(&state, &token, &Uuid::new_v4().to_string()).is_err());
        assert!(jwt::verify_token(&state.jwt_keys, &state.config, &token).is_err());
    }

    #[tokio::test]
    async fn consent_requests_validate_retained_signer_and_reject_retired_or_wrong_subject() {
        let (old, current) = jwt::test_rotation_keys();
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.jwt_keys = old;
        let user_id = Uuid::new_v4().to_string();
        let params: AuthorizeQuery = serde_json::from_value(serde_json::json!({
            "response_type":"code", "client_id":"retained-consent-client",
            "redirect_uri":"https://client.example.test/callback", "scope":"openid email",
            "state":"retained-state", "code_challenge":"retained-pkce",
            "code_challenge_method":"S256"
        }))
        .unwrap();
        let token = sign_consent_request(&state, &user_id, &params, "openid email").unwrap();
        state.jwt_keys = current;
        let restored = verify_consent_request(&state, &token, &user_id).unwrap();
        assert_eq!(restored.client_id, params.client_id);
        assert_eq!(restored.redirect_uri, params.redirect_uri);
        assert_eq!(restored.scope, params.scope);
        assert_eq!(restored.code_challenge, params.code_challenge);
        assert!(verify_consent_request(&state, &token, &Uuid::new_v4().to_string()).is_err());
        let fresh = sign_consent_request(&state, &user_id, &params, "openid email").unwrap();
        state.jwt_keys.retained.clear();
        assert!(verify_consent_request(&state, &token, &user_id).is_err());
        verify_consent_request(&state, &fresh, &user_id).unwrap();
    }

    #[test]
    fn consent_decision_form_defaults_service_access_to_deny() {
        let form: ConsentDecisionForm = serde_json::from_value(serde_json::json!({
            "response_type": "code",
            "client_id": "client-1",
            "redirect_uri": "http://localhost/callback",
            "scope": "openid",
            "consent_request": "signed",
            "decision": "allow",
        }))
        .expect("deserialize form");

        assert!(!form.allow_all_services);
        assert!(form.allowed_service_ids.is_empty());
    }

    #[derive(Serialize)]
    struct TestDpopClaims {
        htm: String,
        htu: String,
        iat: i64,
        jti: String,
    }

    fn sign_test_dpop_proof(
        encoding_key: &EncodingKey,
        jwk: &jsonwebtoken::jwk::Jwk,
        htu: &str,
    ) -> String {
        let mut header = Header::new(Algorithm::ES256);
        header.typ = Some("dpop+jwt".to_string());
        header.jwk = Some(jwk.clone());
        encode(
            &header,
            &TestDpopClaims {
                htm: "POST".to_string(),
                htu: htu.to_string(),
                iat: Utc::now().timestamp(),
                jti: Uuid::new_v4().to_string(),
            },
            encoding_key,
        )
        .expect("sign DPoP proof")
    }

    async fn insert_public_client(db: &mongodb::Database, client_id: &str, allowed_scopes: &str) {
        let now = Utc::now();
        let client = OauthClient {
            token_issuer: None,
            id: client_id.to_string(),
            client_name: "Public Broker Test Client".to_string(),
            client_secret_hash: String::new(),
            // Register both a loopback callback (served as the 200 success page
            // for MCP/CLI clients) and a hosted https callback (served as a bare
            // 302). Silent-issuance tests that assert the canonical 302 redirect
            // use the hosted URI; loopback-only tests keep using localhost.
            redirect_uris: vec![
                "http://localhost/callback".to_string(),
                "https://app.example/callback".to_string(),
            ],
            allowed_scopes: allowed_scopes.to_string(),
            scope_provenance: Default::default(),
            grant_types: "authorization_code refresh_token".to_string(),
            client_type: "public".to_string(),
            is_active: true,
            delegation_scopes: String::new(),
            default_service_catalog_slugs: Vec::new(),
            broker_capability_enabled: false,
            first_party_management: false,
            organization_directory_enabled: false,
            client_key_renewal_enabled: false,
            identity_event_url: None,
            identity_event_secret_encrypted: None,
            identity_event_generation: None,
            org_ids: Vec::new(),
            revocation_webhook_url: None,
            revocation_webhook_secret_encrypted: None,
            connection_webhook_url: None,
            connection_webhook_secret_encrypted: None,
            connection_webhook_key_id: None,
            secret_context_versions: Default::default(),
            connection_webhook_enabled: false,
            created_by: Some("test".to_string()),
            created_at: now,
            updated_at: now,
        };
        db.collection::<OauthClient>(OAUTH_CLIENTS)
            .insert_one(client)
            .await
            .expect("insert public client");
    }

    async fn insert_binding_for_client(
        state: &AppState,
        client_id: &str,
        raw_binding_id: &str,
        user_id: &str,
        scopes: Vec<String>,
    ) {
        let user_uuid = Uuid::parse_str(user_id).expect("valid user id");
        let (refresh_jwt, refresh_jti) =
            jwt::generate_refresh_token(&state.jwt_keys, &state.config, &user_uuid)
                .expect("generate refresh jwt");
        let consent =
            match consent_service::check_consent(&state.db, user_id, client_id, &scopes.join(" "))
                .await
                .unwrap()
            {
                Some(consent) => consent,
                None => consent_service::grant_consent_with_services(
                    &state.db,
                    user_id,
                    client_id,
                    &scopes.join(" "),
                    None,
                )
                .await
                .unwrap(),
            };
        let reference = consent_service::ensure_issuance_reference(&state.db, &consent)
            .await
            .unwrap();
        let now = Utc::now();
        let refresh = RefreshToken {
            protected_consent: Some(reference),
            id: Uuid::new_v4().to_string(),
            jti: refresh_jti.clone(),
            client_id: client_id.to_string(),
            user_id: user_id.to_string(),
            session_id: None,
            scope: Some(scopes.join(" ")),
            expires_at: now + Duration::days(7),
            revoked: false,
            replaced_by: None,
            revoked_at: None,
            resource_uris: Vec::new(),
            allowed_service_ids: consent.allowed_service_ids.clone().unwrap_or_default(),
            allow_all_services: consent.allow_all_services,
            created_at: now,
        };
        state
            .db
            .collection::<RefreshToken>(REFRESH_TOKENS)
            .insert_one(refresh)
            .await
            .expect("insert refresh token");

        let binding_hash = hash_binding_id(raw_binding_id);
        let refresh_token_encrypted = oauth_broker_record_service::encrypt(
            &state.encryption_keys,
            &binding_hash,
            user_id,
            client_id,
            refresh_jwt.as_bytes(),
        )
        .await
        .expect("encrypt binding refresh token");
        let binding = OauthBrokerBinding {
            secret_context_versions: oauth_broker_record_service::versions(&state.encryption_keys),
            id: binding_hash,
            client_id: client_id.to_string(),
            user_id: user_id.to_string(),
            refresh_token_jti: refresh_jti,
            refresh_token_encrypted: Some(refresh_token_encrypted),
            scopes,
            external_subject: None,
            cnf: None,
            rotation_version: 0,
            grant_version: 0,
            revoked: false,
            last_used_at: None,
            revoked_at: None,
            revoke_reason: None,
            created_at: now,
        };
        state
            .db
            .collection::<OauthBrokerBinding>(OAUTH_BROKER_BINDINGS)
            .insert_one(binding)
            .await
            .expect("insert broker binding");
    }

    async fn load_binding(db: &mongodb::Database, raw_binding_id: &str) -> OauthBrokerBinding {
        db.collection::<OauthBrokerBinding>(OAUTH_BROKER_BINDINGS)
            .find_one(doc! { "_id": hash_binding_id(raw_binding_id) })
            .await
            .expect("query binding")
            .expect("binding exists")
    }

    async fn insert_person_user(db: &mongodb::Database, user_id: &str) {
        db.collection::<crate::models::user::User>(USERS)
            .insert_one(test_user(user_id, UserType::Person))
            .await
            .expect("insert user");
    }

    mod org_memberships {
        use super::*;
        use crate::services::oauth_client_service::{AdminUpdateClient, admin_update_client};
        use serde_json::{Value, json};

        const BASE: &str = "openid roles groups offline_access";
        const SCOPED: &str = "openid roles groups offline_access org_memberships:read";
        const CALLBACK: &str = "https://app.example/callback";
        const VERIFIER: &str = "userinfo-organization-memberships-pkce-verifier-123456789";

        async fn directory(
            state: &AppState,
            credentials: &str,
            checks: Value,
        ) -> (StatusCode, Value) {
            let (status, body) = directory_raw(state, credentials, json!({"checks":checks})).await;
            (status, serde_json::from_slice(&body).unwrap())
        }

        async fn directory_raw(
            state: &AppState,
            credentials: &str,
            request: Value,
        ) -> (StatusCode, axum::body::Bytes) {
            use tower::ServiceExt;
            let auth = base64::engine::general_purpose::STANDARD.encode(credentials);
            let response = axum::Router::new()
                .route(
                    "/oauth/organization-memberships",
                    axum::routing::post(organization_memberships),
                )
                .with_state(state.clone())
                .oneshot(
                    axum::http::Request::post("/oauth/organization-memberships")
                        .header(header::AUTHORIZATION, format!("Basic {auth}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(axum::body::Body::from(request.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            if response.status() == StatusCode::TOO_MANY_REQUESTS {
                assert!(response.headers().contains_key(header::RETRY_AFTER))
            }
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 65536)
                .await
                .unwrap();
            (status, body)
        }

        #[tokio::test]
        async fn directory_people_preserves_legacy_bytes_and_checks_live_accounts_in_order() {
            let db = crate::test_utils::connect_transaction_test_database("directory_people").await;
            let state = test_app_state(db.clone());
            let secret = crate::crypto::token::generate_random_token();
            let basic = format!("client:{secret}");
            insert_public_client(&db, "client", BASE).await;
            db.collection::<bson::Document>(OAUTH_CLIENTS).update_one(doc!{},doc!{"$set":{
                "client_type":"confidential","client_secret_hash":crate::crypto::token::hash_token(&secret),
                "organization_directory_enabled":true
            }}).await.unwrap();
            let call = |request| directory_raw(&state, &basic, request);
            let users = db.collection::<bson::Document>(USERS);
            let was_disabled = bson::DateTime::parse_rfc3339_str("2026-12-24T16:00:00Z").unwrap();
            users.insert_many([
                doc!{"_id":"person","user_type":"person","is_active":true,"email":"private@example.test"},
                doc!{"_id":"old","is_active":true},
                doc!{"_id":"org","user_type":"org","is_active":true},
                doc!{"_id":"disabled","user_type":"person","is_active":false,"last_disabled_at":was_disabled},
                doc!{"_id":"enabled_again","user_type":"person","is_active":true,"last_disabled_at":was_disabled},
                doc!{"_id":"deleting","user_type":"person","is_active":true,"platform_personal_deleting":true},
                doc!{"_id":"other","user_type":"other","is_active":true},
            ]).await.unwrap();
            db.collection::<bson::Document>(SERVICE_ACCOUNTS)
                .insert_one(doc! {"_id":"service","is_active":true})
                .await
                .unwrap();
            db.collection::<crate::models::org_membership::OrgMembership>(ORG_MEMBERSHIPS)
                .insert_one(test_membership("org", "person", OrgRole::Viewer, None))
                .await
                .unwrap();
            let pair = json!({"organization_id":"org","subject":"person"});
            let role = json!({"organization_id":"org","subject":"person","role":"viewer"});
            let (status, bytes) = call(json!({"checks":[pair]})).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(bytes, json!({"memberships":[role]}).to_string());
            let (status, bytes) = call(json!({"checks":[pair,pair],
                "people":["person","disabled","org","missing","deleting","service","other","old","person","enabled_again"]})).await;
            assert_eq!(status, StatusCode::OK);
            let answers = serde_json::from_slice::<Value>(&bytes).unwrap();
            crate::client_contract::assert_matches("/people", &answers);
            assert_eq!(
                answers,
                json!({
                    "memberships":[role,role],"people":[
                        {"subject":"person","active":true},{"subject":"disabled","active":false},
                        {"subject":"org","active":false},{"subject":"missing","active":false},
                        {"subject":"deleting","active":false},{"subject":"service","active":false},
                        {"subject":"other","active":false},{"subject":"old","active":true},
                        {"subject":"person","active":true},
                        {"subject":"enabled_again","active":true,"last_disabled_at":"2026-12-24T16:00:00Z"}
                    ]
                })
            );
            let only = json!({"checks":[],"people":["person"]});
            users.delete_one(doc! {"_id":"person"}).await.unwrap();
            let (status, bytes) = call(only.clone()).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({"memberships":[],"people":[{"subject":"person","active":false}]})
            );
            let (_, empty) = call(json!({"checks":[pair],"people":[]})).await;
            assert_eq!(
                serde_json::from_slice::<Value>(&empty).unwrap()["people"],
                json!([])
            );
            for bad in [
                json!({"people":["person"]}),
                json!({"checks":[],"people":[]}),
                json!({"checks":[pair],"people":null}),
                json!({"checks":[],"people":["   "]}),
                json!({"checks":[],"people":["é".repeat(65)]}),
                json!({"checks":[pair],"people":vec!["person";100]}),
            ] {
                assert_eq!(call(bad).await.0, StatusCode::BAD_REQUEST);
            }
            let (status, bytes) =
                call(json!({"checks":[pair],"people":vec!["é".repeat(64);99]})).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap()["people"]
                    .as_array()
                    .unwrap()
                    .len(),
                99
            );

            // Fail only this database's people read, after successful client and rate checks.
            users.drop().await.unwrap();
            db.collection::<bson::Document>("broken")
                .insert_one(doc! {"_id":"person","zero":0})
                .await
                .unwrap();
            db.run_command(doc! {"create":USERS,"viewOn":"broken",
            "pipeline":[{"$set":{"is_active":{"$divide":[1,"$zero"]}}}]})
                .await
                .unwrap();
            let (status, bytes) = call(only).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(
                bytes,
                json!({"error":"temporarily_unavailable"}).to_string()
            );
            db.drop().await.unwrap();
        }

        #[tokio::test]
        async fn directory_confirms_only_the_named_owner_of_an_active_general_service_account() {
            let db =
                crate::test_utils::connect_transaction_test_database("directory_accounts").await;
            let state = test_app_state(db.clone());
            let secret = crate::crypto::token::generate_random_token();
            let basic = format!("client:{secret}");
            insert_public_client(&db, "client", BASE).await;
            db.collection::<bson::Document>(OAUTH_CLIENTS).update_one(doc!{},doc!{"$set":{
                "client_type":"confidential","client_secret_hash":crate::crypto::token::hash_token(&secret),
                "organization_directory_enabled":true
            }}).await.unwrap();
            let users = db.collection::<User>(USERS);
            for (id, kind, active) in [
                ("person", UserType::Person, true),
                ("org", UserType::Org, true),
                ("other", UserType::Org, true),
                ("closed", UserType::Org, false),
            ] {
                let mut account = test_user(id, kind);
                account.is_active = active;
                users.insert_one(account).await.unwrap();
            }
            let accounts = db.collection::<bson::Document>(SERVICE_ACCOUNTS);
            accounts.insert_many([
                doc!{"_id":"general","is_active":true,"purpose":"general","created_by":"person","owner_user_id":"org"},
                doc!{"_id":"legacy","is_active":true,"created_by":"org"},
                doc!{"_id":"off","is_active":false,"purpose":"general","created_by":"person","owner_user_id":"org"},
                doc!{"_id":"editor","is_active":true,"purpose":"catalog_editor","created_by":"person","owner_user_id":"org"},
                doc!{"_id":"curation","is_active":true,"purpose":"curation","created_by":"person","owner_user_id":"org"},
                doc!{"_id":"personal","is_active":true,"purpose":"general","created_by":"person"},
                doc!{"_id":"orphan","is_active":true,"purpose":"general","created_by":"person","owner_user_id":"closed"},
            ]).await.unwrap();
            let expected = [
                ("org", "general", true),
                ("other", "general", false),
                ("org", "legacy", true),
                ("org", "off", false),
                ("org", "editor", false),
                ("org", "curation", false),
                ("person", "personal", false),
                ("org", "personal", false),
                ("closed", "orphan", false),
                ("org", "person", false),
                ("org", "missing", false),
                ("org", "general", true),
            ];
            let ask: Vec<_> = expected
                .iter()
                .map(|(org, id, _)| json!({"organization_id":org,"subject":id}))
                .collect();
            let answers: Vec<_> = expected
                .iter()
                .map(|(org, id, owned)| json!({"organization_id":org,"subject":id,"owned":owned}))
                .collect();
            let call = |request| directory_raw(&state, &basic, request);
            let (status, bytes) = call(json!({"checks":[],"service_accounts":ask})).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({"memberships":[],"service_accounts":answers})
            );

            // One request can ask all three, and the next answer is live.
            let pair = json!({"organization_id":"org","subject":"general"});
            accounts
                .update_one(
                    doc! {"_id":"general"},
                    doc! {"$set":{"owner_user_id":"other"}},
                )
                .await
                .unwrap();
            let (status, bytes) =
                call(json!({"checks":[pair],"people":["person"],"service_accounts":[pair]})).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({
                    "memberships":[{"organization_id":"org","subject":"general","role":null}],
                    "people":[{"subject":"person","active":true}],
                    "service_accounts":[{"organization_id":"org","subject":"general","owned":false}]
                })
            );
            for bad in [
                json!({"checks":[],"service_accounts":[]}),
                json!({"checks":[],"service_accounts":null}),
                json!({"checks":[],"service_accounts":["general"]}),
                json!({"checks":[],"service_accounts":[{"organization_id":" ","subject":"general"}]}),
                json!({"checks":[pair],"service_accounts":vec![pair.clone();100]}),
            ] {
                assert_eq!(call(bad).await.0, StatusCode::BAD_REQUEST);
            }

            // Without approval only the application's own organizations can be asked,
            // and nothing else in the same request.
            let clients = db.collection::<bson::Document>(OAUTH_CLIENTS);
            let mine = json!({"organization_id":"org","subject":"legacy"});
            let accounts_only = json!({"checks":[],"service_accounts":[mine]});
            for (owner, listed, status) in [
                ("person", vec![], StatusCode::FORBIDDEN),
                ("other", vec!["closed"], StatusCode::FORBIDDEN),
                ("org", vec![], StatusCode::OK),
                ("person", vec!["org"], StatusCode::OK),
            ] {
                clients
                    .update_one(
                        doc! {},
                        doc! {"$set":{"organization_directory_enabled":false,
                        "created_by":owner,"org_ids":listed}},
                    )
                    .await
                    .unwrap();
                let (answer, bytes) = call(accounts_only.clone()).await;
                assert_eq!(answer, status, "{owner}");
                if status == StatusCode::OK {
                    assert_eq!(
                        serde_json::from_slice::<Value>(&bytes).unwrap()["service_accounts"][0]["owned"],
                        true
                    );
                }
                for more in [
                    json!({"checks":[mine],"service_accounts":[mine]}),
                    json!({"checks":[],"people":["person"],"service_accounts":[mine]}),
                    json!({"checks":[],"people":[],"service_accounts":[mine]}),
                    json!({"checks":[],"service_accounts":[mine,{"organization_id":"other","subject":"general"}]}),
                    json!({"checks":[mine]}),
                    json!({}),
                ] {
                    assert_eq!(call(more).await.0, StatusCode::FORBIDDEN, "{owner}");
                }
            }
            db.drop().await.unwrap();
        }

        #[tokio::test]
        async fn directory_checks_live_approval_absence_order_limits_and_errors() {
            let db = crate::test_utils::connect_transaction_test_database("org_directory").await;
            let state = test_app_state(db.clone());
            let clients = db.collection::<bson::Document>(OAUTH_CLIENTS);
            insert_public_client(&db, "client", BASE).await;
            let secret = crate::crypto::token::generate_random_token();
            let basic = format!("client:{secret}");
            let pair = |org: &str, user: &str| json!({"organization_id":org,"subject":user});
            let valid = pair("org", "user");
            let request = || directory(&state, &basic, json!([valid]));
            assert_eq!(
                request().await,
                (StatusCode::UNAUTHORIZED, json!({"error":"invalid_client"}))
            );
            clients.update_one(doc!{},doc!{"$set":{"client_type":"confidential","client_secret_hash":crate::crypto::token::hash_token(&secret)}}).await.unwrap();
            assert_eq!(request().await.0, StatusCode::FORBIDDEN);
            clients
                .update_one(
                    doc! {},
                    doc! {"$set":{"organization_directory_enabled":true,"is_active":false}},
                )
                .await
                .unwrap();
            assert_eq!(request().await.0, StatusCode::UNAUTHORIZED);
            clients
                .update_one(doc! {}, doc! {"$set":{"is_active":true}})
                .await
                .unwrap();
            assert_eq!(
                directory(&state, "client:incorrect", json!([valid]))
                    .await
                    .0,
                StatusCode::UNAUTHORIZED
            );
            for bad in [
                json!([]),
                json!(vec![valid.clone(); 101]),
                json!([pair("", "user")]),
                json!([{}]),
            ] {
                assert_eq!(
                    directory(&state, &basic, bad).await.0,
                    StatusCode::BAD_REQUEST
                );
            }
            let users = db.collection::<User>(USERS);
            for (id, kind, active) in [
                ("user", UserType::Person, true),
                ("inactive", UserType::Person, false),
                ("other", UserType::Person, true),
                ("org", UserType::Org, true),
                ("closed", UserType::Org, false),
            ] {
                let mut account = test_user(id, kind);
                account.is_active = active;
                users.insert_one(account).await.unwrap();
            }
            let rows =
                db.collection::<crate::models::org_membership::OrgMembership>(ORG_MEMBERSHIPS);
            let mut checks = vec![valid.clone()];
            for (org, subject) in [
                ("org", "user"),
                ("org", "inactive"),
                ("org", "missing"),
                ("missing", "user"),
                ("closed", "user"),
                ("org", "other"),
            ] {
                let mut membership = test_membership(org, subject, OrgRole::Viewer, None);
                if subject == "other" {
                    membership.revoked_at = Some(Utc::now())
                }
                rows.insert_one(membership).await.unwrap();
                checks.push(pair(org, subject));
            }
            checks.push(pair("closed", "other"));
            checks.push(valid.clone());
            let (status, result) = directory(&state, &basic, json!(checks)).await;
            assert_eq!(status, StatusCode::OK);
            let last = checks.len() - 1;
            for (i, item) in checks.iter_mut().enumerate() {
                item["role"] = if i < 2 || i == last {
                    json!("viewer")
                } else {
                    Value::Null
                };
            }
            assert_eq!(result, json!({"memberships":checks}));
            crate::client_contract::assert_matches("/memberships", &result);
            assert_eq!(
                directory(&state, &basic, json!(vec![valid.clone(); 100]))
                    .await
                    .0,
                StatusCode::OK
            );
            crate::services::coordination_service::TEST_RATE_WINDOW_NOW
                .scope(std::cell::Cell::new(bson::DateTime::now()), async {
                    assert_eq!(request().await.0, StatusCode::OK);
                    db.collection::<bson::Document>(
                        crate::models::coordination::RATE_WINDOW_COLLECTION_NAME,
                    )
                    .update_one(
                        doc! {"namespace":"oauth_organization_memberships"},
                        doc! {"$set":{"count":60_i64}},
                    )
                    .await
                    .unwrap();
                    assert_eq!(request().await.0, StatusCode::TOO_MANY_REQUESTS);
                })
                .await;
            db.collection::<bson::Document>(
                crate::models::coordination::RATE_WINDOW_COLLECTION_NAME,
            )
            .delete_many(doc! {"namespace":"oauth_organization_memberships"})
            .await
            .unwrap();
            rows.update_one(
                doc! {"member_user_id":"user","org_user_id":"org"},
                doc! {"$set":{"role":"invalid"}},
            )
            .await
            .unwrap();
            assert_eq!(request().await.0, StatusCode::SERVICE_UNAVAILABLE);
            clients
                .update_one(
                    doc! {},
                    doc! {"$set":{"organization_directory_enabled":false}},
                )
                .await
                .unwrap();
            assert_eq!(request().await.0, StatusCode::FORBIDDEN);
            let unavailable = crate::test_utils::test_app_state_no_db().await;
            assert_eq!(
                directory(&unavailable, &basic, json!([valid])).await.0,
                StatusCode::SERVICE_UNAVAILABLE
            );
            db.drop().await.unwrap();
        }

        fn redirect_param(response: &Response, name: &str) -> String {
            assert_eq!(response.status(), StatusCode::FOUND);
            url::Url::parse(response.headers()[header::LOCATION].to_str().unwrap())
                .unwrap()
                .query_pairs()
                .find(|(key, _)| key == name)
                .unwrap()
                .1
                .into_owned()
        }

        async fn approve(
            state: &AppState,
            user: &str,
            client: &str,
            scope: &str,
        ) -> AppResult<String> {
            let mut params = json!({
                "response_type": "code", "client_id": client, "redirect_uri": CALLBACK,
                "scope": scope, "prompt": "consent", "code_challenge_method": "S256",
                "code_challenge": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER)),
            });
            let auth = || OptionalAuthUser(Some(crate::test_utils::test_auth_user(user)));
            let query = serde_json::from_value(params.clone()).unwrap();
            let review = authorize_inner(state, auth(), &query, true, None).await?;
            assert_eq!(redirect_param(&review, "scope"), scope);
            params["consent_request"] = json!(redirect_param(&review, "consent_request"));
            params["decision"] = json!("allow");
            let response = authorize_decision(
                State(state.clone()),
                auth(),
                TelemetryContext::default(),
                Form(serde_json::from_value(params).unwrap()),
            )
            .await?;
            Ok(redirect_param(&response, "code"))
        }

        async fn exchange(state: &AppState, client: &str, code: &str) -> AppResult<TokenResponse> {
            let body = serde_json::from_value(json!({
                "grant_type": "authorization_code", "client_id": client, "code": code,
                "redirect_uri": CALLBACK, "code_verifier": VERIFIER,
            }))
            .unwrap();
            let Json(tokens) = token_inner(
                None,
                state,
                &TelemetryContext::default(),
                &HeaderMap::new(),
                body,
            )
            .await?;
            Ok(tokens)
        }

        async fn info(state: &AppState, token: &str) -> AppResult<axum::body::Bytes> {
            let request = Request::builder()
                .uri("/oauth/userinfo")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(axum::body::Body::empty())
                .unwrap();
            let response = userinfo(State(state.clone()), request).await?;
            assert_eq!(response.status(), StatusCode::OK);
            Ok(axum::body::to_bytes(response.into_body(), 8192)
                .await
                .unwrap())
        }

        async fn memberships(state: &AppState, token: &str) -> Value {
            let json: Value = serde_json::from_slice(&info(state, token).await.unwrap()).unwrap();
            json.get("org_memberships").expect("scoped claim").clone()
        }

        #[tokio::test]
        async fn userinfo_tracks_client_and_member_authority_on_each_call() {
            let db =
                crate::test_utils::connect_transaction_test_database("userinfo_memberships").await;
            let state = test_app_state(db.clone());
            let id = || Uuid::new_v4().to_string();
            let (user, client) = (id(), id());
            let [a, b, other] = {
                let mut ids = [id(), id(), id()];
                ids.sort();
                ids
            };
            insert_person_user(&db, &user).await;
            insert_public_client(&db, &client, SCOPED).await;
            let users = db.collection::<User>(USERS);
            let rows =
                db.collection::<crate::models::org_membership::OrgMembership>(ORG_MEMBERSHIPS);
            for (org, role) in [
                (&b, OrgRole::Admin),
                (&a, OrgRole::Viewer),
                (&other, OrgRole::Member),
            ] {
                users
                    .insert_one(test_user(org, UserType::Org))
                    .await
                    .unwrap();
                rows.insert_one(test_membership(org, &user, role, None))
                    .await
                    .unwrap();
            }
            let code = Box::pin(approve(&state, &user, &client, BASE))
                .await
                .unwrap();
            let ordinary = exchange(&state, &client, &code).await.unwrap();
            let original = info(&state, &ordinary.access_token).await.unwrap();
            let raw: Value = serde_json::from_slice(&original).unwrap();
            assert!(raw["roles"].is_array() && raw["groups"].is_array());
            assert!(raw.get("org_memberships").is_none());

            let code = Box::pin(approve(&state, &user, &client, SCOPED))
                .await
                .unwrap();
            let tokens = exchange(&state, &client, &code).await.unwrap();
            let token = &tokens.access_token;
            use crate::client_contract::{assert_matches, claims_in};
            assert_matches("/grant/sign_in", &serde_json::to_value(&tokens).unwrap());
            assert_matches("/access/person", &claims_in(token));
            for jwt in [token, tokens.id_token.as_ref().unwrap()] {
                let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(jwt.split('.').nth(1).unwrap())
                    .unwrap();
                assert!(
                    serde_json::from_slice::<Value>(&bytes)
                        .unwrap()
                        .get("org_memberships")
                        .is_none()
                );
            }
            assert_eq!(memberships(&state, token).await, json!([]));
            db.collection::<OauthClient>(OAUTH_CLIENTS)
                .update_one(doc! {"_id": &client}, doc! {"$set": {"created_by": &b}})
                .await
                .unwrap();
            let update = |ids| {
                admin_update_client(
                    &db,
                    &client,
                    AdminUpdateClient {
                        org_ids: Some(ids),
                        ..Default::default()
                    },
                )
            };
            let allow = [a.clone(), b.clone()];
            update(&allow).await.unwrap();
            let ordinary_list = info(&state, token).await.unwrap();
            db.collection::<OauthClient>(OAUTH_CLIENTS)
                .update_one(
                    doc! {"_id":&client},
                    doc! {"$set":{"organization_directory_enabled":true}},
                )
                .await
                .unwrap();
            let all: Value = serde_json::from_slice(&info(&state, token).await.unwrap()).unwrap();
            crate::client_contract::assert_matches("/userinfo", &all);
            assert_eq!(
                memberships(&state, token).await,
                json!([
                    {"org_id":a,"role":"viewer","name":"Test Org"},
                    {"org_id":b,"role":"admin","name":"Test Org"},
                    {"org_id":other,"role":"member","name":"Test Org"}
                ])
            );
            assert_eq!(
                info(&state, &ordinary.access_token).await.unwrap(),
                original
            );
            db.collection::<OauthClient>(OAUTH_CLIENTS)
                .update_one(
                    doc! {"_id":&client},
                    doc! {"$set":{"organization_directory_enabled":false}},
                )
                .await
                .unwrap();
            assert_eq!(info(&state, token).await.unwrap(), ordinary_list);
            assert_eq!(
                memberships(&state, token).await,
                json!([
                    {"org_id":a, "role":"viewer"}, {"org_id":b, "role":"admin"}
                ])
            );
            assert_eq!(
                info(&state, &ordinary.access_token).await.unwrap(),
                original
            );
            update(&[]).await.unwrap();
            assert_eq!(
                memberships(&state, token).await,
                json!([{"org_id":b,"role":"admin"}])
            );
            update(&allow).await.unwrap();
            rows.update_one(doc! {"org_user_id":&b}, doc! {"$set":{"role":"member"}})
                .await
                .unwrap();
            assert_eq!(
                memberships(&state, token).await,
                json!([
                    {"org_id":a, "role":"viewer"}, {"org_id":b, "role":"member"}
                ])
            );
            rows.update_one(
                doc! {"org_user_id":&b},
                doc! {"$set":{"revoked_at":bson::DateTime::now()}},
            )
            .await
            .unwrap();
            assert_eq!(
                memberships(&state, token).await,
                json!([{"org_id":a,"role":"viewer"}])
            );
            users
                .update_one(doc! {"_id":&a}, doc! {"$set":{"is_active":false}})
                .await
                .unwrap();
            assert_eq!(memberships(&state, token).await, json!([]));
            admin_update_client(
                &db,
                &client,
                AdminUpdateClient {
                    allowed_scopes: Some(BASE),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(info(&state, token).await.unwrap(), original);
            let body = serde_json::from_value(json!({
                "grant_type": "refresh_token", "client_id": client,
                "refresh_token": ordinary.refresh_token,
            }))
            .unwrap();
            let Json(renewed) = token_inner(
                None,
                &state,
                &TelemetryContext::default(),
                &HeaderMap::new(),
                body,
            )
            .await
            .unwrap();
            assert_matches("/grant/refresh", &serde_json::to_value(&renewed).unwrap());
            assert_matches("/access/person", &claims_in(&renewed.access_token));
            consent_service::revoke_consent(&db, &user, &client)
                .await
                .unwrap();
            assert!(matches!(
                info(&state, token).await,
                Err(AppError::Unauthorized(_))
            ));
            db.drop().await.unwrap();
        }

        #[tokio::test]
        async fn scope_requires_admin_registration_and_a_human_token() {
            let db = crate::test_utils::connect_transaction_test_database("userinfo_scope").await;
            let state = test_app_state(db.clone());
            let user = Uuid::new_v4().to_string();
            let client = Uuid::new_v4().to_string();
            insert_person_user(&db, &user).await;
            insert_public_client(&db, &client, BASE).await;
            assert!(matches!(
                Box::pin(approve(&state, &user, &client, SCOPED)).await,
                Err(AppError::InvalidScope(_))
            ));
            assert!(oauth_client_service::validate_developer_scopes(&[SCOPED.into()]).is_err());
            assert!(oauth_client_service::resolve_dcr_allowed_scopes(Some(SCOPED)).is_err());
            assert_eq!(
                oauth_service::resolve_authorize_scope(None, SCOPED).unwrap(),
                BASE
            );
            for invalid in [vec!["not-a-uuid".into()], vec![user.clone(); 101]] {
                assert!(matches!(
                    admin_update_client(
                        &db,
                        &client,
                        AdminUpdateClient {
                            org_ids: Some(&invalid),
                            ..Default::default()
                        }
                    )
                    .await,
                    Err(AppError::ValidationError(_))
                ));
            }
            // Simulate an outstanding code during a registration change.
            let clients = db.collection::<OauthClient>(OAUTH_CLIENTS);
            clients
                .update_one(
                    doc! {"_id":&client},
                    doc! {"$set":{"allowed_scopes":SCOPED}},
                )
                .await
                .unwrap();
            let pending = Box::pin(approve(&state, &user, &client, SCOPED))
                .await
                .unwrap();
            clients
                .update_one(doc! {"_id":&client}, doc! {"$set":{"allowed_scopes":BASE}})
                .await
                .unwrap();
            assert!(matches!(
                exchange(&state, &client, &pending).await,
                Err(AppError::InvalidScope(_))
            ));
            let (_, _, sa) = revocation_sa(&state, "userinfo").await;
            let raw: Value = serde_json::from_slice(&info(&state, &sa).await.unwrap()).unwrap();
            assert!(raw.get("org_memberships").is_none());
            db.drop().await.unwrap();
        }
    }

    async fn insert_authorization_code(
        db: &mongodb::Database,
        code: &str,
        client_id: &str,
        user_id: &str,
        scope: &str,
    ) {
        let consent =
            consent_service::grant_consent_with_services(db, user_id, client_id, scope, None)
                .await
                .unwrap();
        let reference = consent_service::ensure_issuance_reference(db, &consent)
            .await
            .unwrap();
        let now = Utc::now();
        db.collection::<AuthorizationCode>(AUTH_CODES)
            .insert_one(AuthorizationCode {
                protected_consent: Some(reference),
                incremental_consent: None,

                id: Uuid::new_v4().to_string(),
                code_hash: crate::crypto::token::hash_token(code),
                client_id: client_id.to_string(),
                user_id: user_id.to_string(),
                redirect_uri: "http://localhost/callback".to_string(),
                scope: scope.to_string(),
                code_challenge: None,
                code_challenge_method: None,
                nonce: Some("nonce-1".to_string()),
                external_subject: None,
                binding_grant_id: None,
                resource_uris: Vec::new(),
                allowed_service_ids: Vec::new(),
                allow_all_services: true,
                expires_at: now + Duration::minutes(5),
                used: false,
                created_at: now,
            })
            .await
            .expect("insert authorization code");
    }

    async fn insert_legacy_consent(
        db: &mongodb::Database,
        user_id: &str,
        client_id: &str,
        scopes: &str,
    ) {
        db.collection::<Consent>(CONSENTS)
            .insert_one(Consent {
                service_answers: Vec::new(),
                revision: None,
                write_version: None,
                reviewed_redirect_hash: None,
                issuance_fence: None,
                id: Uuid::new_v4().to_string(),
                user_id: user_id.to_string(),
                client_id: client_id.to_string(),
                scopes: scopes.to_string(),
                allow_all_services: false,
                allowed_service_ids: None,
                granted_at: Utc::now(),
                expires_at: None,
            })
            .await
            .expect("insert legacy consent");
    }

    async fn insert_user_service(db: &mongodb::Database, user_id: &str, slug: &str) -> UserService {
        let now = Utc::now();
        let service = UserService {
            deleted_at: None,
            created_by: None,
            last_change: None,
            id: Uuid::new_v4().to_string(),
            user_id: user_id.to_string(),
            slug: slug.to_string(),
            endpoint_id: Uuid::new_v4().to_string(),
            api_key_id: None,
            credential_binding: None,
            auth_method: "none".to_string(),
            auth_key_name: String::new(),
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
            source: None,
            source_id: None,
            source_app_id: None,
            created_at: now,
            updated_at: now,
            state_version: 1,
            rotation_predecessor_id: None,
            credential_verification: None,
        };
        crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
            .insert_one(&service)
            .await
            .expect("insert user service");
        service
    }

    async fn insert_test_service(
        db: &mongodb::Database,
        owner_id: &str,
        service_id: &str,
        slug: &str,
    ) -> UserService {
        let service = test_user_service(
            service_id,
            owner_id,
            slug,
            &Uuid::new_v4().to_string(),
            None,
            None,
        );
        crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
            .insert_one(&service)
            .await
            .expect("insert test service");
        service
    }

    #[tokio::test]
    async fn validate_allowed_service_ids_accepts_proxyable_org_service() {
        let Some(db) = connect_test_database("oauth_consent_org_service_allowed").await else {
            return;
        };
        let actor_id = Uuid::new_v4().to_string();
        let org_id = Uuid::new_v4().to_string();
        let service_id = Uuid::new_v4().to_string();

        db.collection::<User>(USERS)
            .insert_many([
                test_user(&actor_id, UserType::Person),
                test_user(&org_id, UserType::Org),
            ])
            .await
            .expect("insert users");
        db.collection::<crate::models::org_membership::OrgMembership>(ORG_MEMBERSHIPS)
            .insert_one(test_membership(&org_id, &actor_id, OrgRole::Member, None))
            .await
            .expect("insert membership");
        insert_test_service(&db, &org_id, &service_id, "org-openai").await;

        validate_allowed_service_ids(&db, &actor_id, &[service_id])
            .await
            .expect("proxyable org service should be grantable");
    }

    #[tokio::test]
    async fn validate_allowed_service_ids_rejects_unproxyable_org_services() {
        let Some(db) = connect_test_database("oauth_consent_org_service_denied").await else {
            return;
        };
        let member_id = Uuid::new_v4().to_string();
        let scoped_member_id = Uuid::new_v4().to_string();
        let viewer_id = Uuid::new_v4().to_string();
        let outsider_id = Uuid::new_v4().to_string();
        let org_id = Uuid::new_v4().to_string();
        let service_id = Uuid::new_v4().to_string();
        let admin_only_service_id = Uuid::new_v4().to_string();

        db.collection::<User>(USERS)
            .insert_many([
                test_user(&member_id, UserType::Person),
                test_user(&scoped_member_id, UserType::Person),
                test_user(&viewer_id, UserType::Person),
                test_user(&outsider_id, UserType::Person),
                test_user(&org_id, UserType::Org),
            ])
            .await
            .expect("insert users");
        db.collection::<crate::models::org_membership::OrgMembership>(ORG_MEMBERSHIPS)
            .insert_many([
                test_membership(&org_id, &member_id, OrgRole::Member, None),
                test_membership(
                    &org_id,
                    &scoped_member_id,
                    OrgRole::Member,
                    Some(vec![Uuid::new_v4().to_string()]),
                ),
                test_membership(&org_id, &viewer_id, OrgRole::Viewer, None),
            ])
            .await
            .expect("insert memberships");

        insert_test_service(&db, &org_id, &service_id, "org-openai").await;
        let mut admin_only =
            insert_test_service(&db, &org_id, &admin_only_service_id, "org-admin").await;
        admin_only.admin_only = true;
        db.collection::<UserService>(USER_SERVICES)
            .replace_one(doc! { "_id": &admin_only.id }, &admin_only)
            .await
            .expect("mark service admin_only");

        for (actor_id, denied_service_id) in [
            (&viewer_id, &service_id),
            (&scoped_member_id, &service_id),
            (&member_id, &admin_only_service_id),
            (&outsider_id, &service_id),
        ] {
            let err = validate_allowed_service_ids(
                &db,
                actor_id,
                std::slice::from_ref(denied_service_id),
            )
            .await
            .expect_err("unproxyable org service should be rejected");
            assert!(matches!(err, AppError::BadRequest(msg) if msg.contains("unknown service")));
        }
    }

    fn resource_uri(slug: &str) -> String {
        format!("http://localhost:3001/api/v1/proxy/s/{slug}")
    }

    #[tokio::test]
    async fn authorize_inner_threads_stored_service_consent_into_code() {
        let Some(db) = connect_test_database("oauth_stored_service_consent_code").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let client_id = "stored-service-consent-client";
        let allowed_service_ids = vec!["svc-allowed".to_string()];

        insert_person_user(&db, &user_id).await;
        insert_public_client(&db, client_id, "openid").await;
        let consent = consent_service::grant_consent_with_services(
            &db,
            &user_id,
            client_id,
            "openid",
            Some(allowed_service_ids.clone()),
        )
        .await
        .expect("grant restricted consent");

        let params = AuthorizeQuery {
            service_access_mode: None,
            include_granted_scopes: false,
            requested_service_ids: Vec::new(),
            incremental_consent: None,
            machine_approval_request_id: None,
            consent_request_iat: None,
            consent_request_fence: None,
            response_type: "code".to_string(),
            client_id: client_id.to_string(),
            redirect_uri: "http://localhost/callback".to_string(),
            scope: Some("openid".to_string()),
            state: Some("state-1".to_string()),
            code_challenge: Some("challenge".to_string()),
            code_challenge_method: Some("S256".to_string()),
            nonce: None,
            external_subject_platform: None,
            external_subject_tenant: None,
            external_subject_external_user_id: None,
            binding_grant_id: None,
            prompt: None,
            request_uri: None,
            resource: Vec::new(),
        };

        consent_service::record_reviewed_redirect(&db, &consent, &params.redirect_uri)
            .await
            .unwrap();
        let _response = authorize_inner(
            &state,
            OptionalAuthUser(Some(crate::test_utils::test_auth_user(&user_id))),
            &params,
            true,
            None,
        )
        .await
        .expect("authorize without prompting");

        let stored = db
            .collection::<AuthorizationCode>(AUTH_CODES)
            .find_one(doc! { "client_id": client_id, "user_id": &user_id })
            .await
            .expect("query authorization code")
            .expect("authorization code exists");
        assert!(!stored.allow_all_services);
        assert_eq!(stored.allowed_service_ids, allowed_service_ids);
    }

    #[tokio::test]
    async fn public_repeat_authorization_reviews_a_different_registered_redirect() {
        let db = connect_test_database("oauth_repeat_redirect")
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        let user = Uuid::new_v4().to_string();
        let client = "review-client";
        insert_person_user(&db, &user).await;
        insert_public_client(&db, client, "openid").await;
        let consent =
            consent_service::grant_consent_with_services(&db, &user, client, "openid", None)
                .await
                .unwrap();
        db.collection::<Consent>(CONSENTS).update_one(
            doc! {"_id": consent.id},
            doc! {"$set": {"reviewed_redirect_hash": crate::crypto::token::hash_token("http://localhost/callback")}},
        ).await.unwrap();
        let params: AuthorizeQuery = serde_json::from_value(serde_json::json!({
            "response_type":"code", "client_id":client, "redirect_uri":"https://app.example/callback",
            "scope":"openid", "code_challenge":"challenge", "code_challenge_method":"S256"
        })).unwrap();
        use tracing::instrument::WithSubscriber;
        let (file, subscriber) = oauth_service::observations::capture();
        let response = authorize_inner(
            &state,
            OptionalAuthUser(Some(crate::test_utils::test_auth_user(&user))),
            &params,
            true,
            None,
        )
        .with_subscriber(subscriber)
        .await
        .unwrap();
        assert!(
            response.headers()[axum::http::header::LOCATION]
                .to_str()
                .unwrap()
                .starts_with("https://app.example/callback?")
        );
        let log = std::fs::read_to_string(file.path()).unwrap();
        let line = log
            .lines()
            .find(|line| line.contains("oauth_redirect_policy_observation"))
            .unwrap();
        for field in [
            "reviewed_redirect_changed",
            "review-client",
            "public",
            "https",
            "path_matched=true",
        ] {
            assert!(line.contains(field));
        }
        assert!(!line.contains("app.example") && !line.contains("/callback"));
        use crate::services::feature_flag_service as flags;
        flags::set_platform_override(
            &db,
            flags::OAUTH_EXACT_REDIRECTS_FLAG_KEY,
            &flags::FlagTarget::Global,
            true,
            "test",
        )
        .await
        .unwrap();
        let response = authorize_inner(
            &state,
            OptionalAuthUser(Some(crate::test_utils::test_auth_user(&user))),
            &params,
            true,
            None,
        )
        .await
        .unwrap();
        assert!(
            response.headers()[axum::http::header::LOCATION]
                .to_str()
                .unwrap()
                .contains("/oauth-consent?")
        );
        assert_eq!(
            db.collection::<AuthorizationCode>(AUTH_CODES)
                .count_documents(doc! {"client_id": client})
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn authorize_inner_reprompts_when_resource_exceeds_service_consent() {
        let Some(db) = connect_test_database("oauth_resource_exceeds_consent").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let client_id = "resource-exceeds-consent-client";
        let service_a = insert_user_service(&db, &user_id, "svc-a").await;
        let _service_b = insert_user_service(&db, &user_id, "svc-b").await;

        insert_person_user(&db, &user_id).await;
        insert_public_client(&db, client_id, "openid").await;
        consent_service::grant_consent_with_services(
            &db,
            &user_id,
            client_id,
            "openid",
            Some(vec![service_a.id.clone()]),
        )
        .await
        .expect("grant restricted consent");

        let params = AuthorizeQuery {
            service_access_mode: None,
            include_granted_scopes: false,
            requested_service_ids: Vec::new(),
            incremental_consent: None,
            machine_approval_request_id: None,
            consent_request_iat: None,
            consent_request_fence: None,
            response_type: "code".to_string(),
            client_id: client_id.to_string(),
            redirect_uri: "http://localhost/callback".to_string(),
            scope: Some("openid".to_string()),
            state: Some("state-1".to_string()),
            code_challenge: Some("challenge".to_string()),
            code_challenge_method: Some("S256".to_string()),
            nonce: None,
            external_subject_platform: None,
            external_subject_tenant: None,
            external_subject_external_user_id: None,
            binding_grant_id: None,
            prompt: None,
            request_uri: None,
            resource: vec![resource_uri("svc-b")],
        };

        let response = authorize_inner(
            &state,
            OptionalAuthUser(Some(crate::test_utils::test_auth_user(&user_id))),
            &params,
            true,
            None,
        )
        .await
        .expect("uncovered resource redirects to consent page");

        assert_eq!(response.status(), StatusCode::FOUND);
        let location = response
            .headers()
            .get(axum::http::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .expect("redirect location");
        assert!(location.contains("/oauth-consent?"));
        assert!(
            location
                .contains("resource=http%3A%2F%2Flocalhost%3A3001%2Fapi%2Fv1%2Fproxy%2Fs%2Fsvc-b")
        );

        let code_count = db
            .collection::<AuthorizationCode>(AUTH_CODES)
            .count_documents(doc! { "client_id": client_id, "user_id": &user_id })
            .await
            .expect("count authorization codes");
        assert_eq!(code_count, 0);
    }

    #[tokio::test]
    async fn authorize_inner_silent_when_requested_resource_is_consented() {
        let Some(db) = connect_test_database("oauth_resource_within_consent").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let client_id = "resource-within-consent-client";
        let service_a = insert_user_service(&db, &user_id, "svc-a").await;

        insert_person_user(&db, &user_id).await;
        insert_public_client(&db, client_id, "openid").await;
        let consent = consent_service::grant_consent_with_services(
            &db,
            &user_id,
            client_id,
            "openid",
            Some(vec![service_a.id.clone()]),
        )
        .await
        .expect("grant restricted consent");

        let params = AuthorizeQuery {
            service_access_mode: None,
            include_granted_scopes: false,
            requested_service_ids: Vec::new(),
            incremental_consent: None,
            machine_approval_request_id: None,
            consent_request_iat: None,
            consent_request_fence: None,
            response_type: "code".to_string(),
            client_id: client_id.to_string(),
            redirect_uri: "https://app.example/callback".to_string(),
            scope: Some("openid".to_string()),
            state: Some("state-1".to_string()),
            code_challenge: Some("challenge".to_string()),
            code_challenge_method: Some("S256".to_string()),
            nonce: None,
            external_subject_platform: None,
            external_subject_tenant: None,
            external_subject_external_user_id: None,
            binding_grant_id: None,
            prompt: None,
            request_uri: None,
            resource: vec![resource_uri("svc-a")],
        };

        consent_service::record_reviewed_redirect(&db, &consent, &params.redirect_uri)
            .await
            .unwrap();
        let response = authorize_inner(
            &state,
            OptionalAuthUser(Some(crate::test_utils::test_auth_user(&user_id))),
            &params,
            true,
            None,
        )
        .await
        .expect("covered resource issues code silently");

        assert_eq!(response.status(), StatusCode::FOUND);
        let location = response
            .headers()
            .get(axum::http::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .expect("redirect location");
        assert!(location.starts_with("https://app.example/callback?code="));

        let stored = db
            .collection::<AuthorizationCode>(AUTH_CODES)
            .find_one(doc! { "client_id": client_id, "user_id": &user_id })
            .await
            .expect("query authorization code")
            .expect("authorization code exists");
        assert!(!stored.allow_all_services);
        assert_eq!(stored.allowed_service_ids, vec![service_a.id]);
        assert_eq!(stored.resource_uris, vec![resource_uri("svc-a")]);
    }

    #[tokio::test]
    async fn authorize_inner_prompt_none_uncovered_resource_returns_consent_required() {
        let Some(db) = connect_test_database("oauth_resource_prompt_none").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let client_id = "resource-prompt-none-client";
        let service_a = insert_user_service(&db, &user_id, "svc-a").await;
        let _service_b = insert_user_service(&db, &user_id, "svc-b").await;

        insert_person_user(&db, &user_id).await;
        insert_public_client(&db, client_id, "openid").await;
        consent_service::grant_consent_with_services(
            &db,
            &user_id,
            client_id,
            "openid",
            Some(vec![service_a.id]),
        )
        .await
        .expect("grant restricted consent");

        let params = AuthorizeQuery {
            service_access_mode: None,
            include_granted_scopes: false,
            requested_service_ids: Vec::new(),
            incremental_consent: None,
            machine_approval_request_id: None,
            consent_request_iat: None,
            consent_request_fence: None,
            response_type: "code".to_string(),
            client_id: client_id.to_string(),
            redirect_uri: "http://localhost/callback".to_string(),
            scope: Some("openid".to_string()),
            state: Some("state-1".to_string()),
            code_challenge: Some("challenge".to_string()),
            code_challenge_method: Some("S256".to_string()),
            nonce: None,
            external_subject_platform: None,
            external_subject_tenant: None,
            external_subject_external_user_id: None,
            binding_grant_id: None,
            prompt: Some("none".to_string()),
            request_uri: None,
            resource: vec![resource_uri("svc-b")],
        };

        let response = authorize_inner(
            &state,
            OptionalAuthUser(Some(crate::test_utils::test_auth_user(&user_id))),
            &params,
            true,
            None,
        )
        .await
        .expect("prompt=none returns OAuth error redirect");

        assert_eq!(response.status(), StatusCode::FOUND);
        let location = response
            .headers()
            .get(axum::http::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .expect("redirect location");
        assert!(location.contains("error=consent_required"));

        let code_count = db
            .collection::<AuthorizationCode>(AUTH_CODES)
            .count_documents(doc! { "client_id": client_id, "user_id": &user_id })
            .await
            .expect("count authorization codes");
        assert_eq!(code_count, 0);
    }

    #[tokio::test]
    async fn authorize_inner_legacy_consent_requires_interactive_reconsent() {
        let Some(db) = connect_test_database("oauth_legacy_consent_reprompt").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let client_id = "legacy-consent-client";

        insert_person_user(&db, &user_id).await;
        insert_public_client(&db, client_id, "openid").await;
        insert_legacy_consent(&db, &user_id, client_id, "openid").await;

        let params = AuthorizeQuery {
            service_access_mode: None,
            include_granted_scopes: false,
            requested_service_ids: Vec::new(),
            incremental_consent: None,
            machine_approval_request_id: None,
            consent_request_iat: None,
            consent_request_fence: None,
            response_type: "code".to_string(),
            client_id: client_id.to_string(),
            redirect_uri: "http://localhost/callback".to_string(),
            scope: Some("openid".to_string()),
            state: Some("state-1".to_string()),
            code_challenge: Some("challenge".to_string()),
            code_challenge_method: Some("S256".to_string()),
            nonce: None,
            external_subject_platform: None,
            external_subject_tenant: None,
            external_subject_external_user_id: None,
            binding_grant_id: None,
            prompt: None,
            request_uri: None,
            resource: Vec::new(),
        };

        let response = authorize_inner(
            &state,
            OptionalAuthUser(Some(crate::test_utils::test_auth_user(&user_id))),
            &params,
            true,
            None,
        )
        .await
        .expect("legacy consent redirects to consent page");

        assert_eq!(response.status(), StatusCode::FOUND);
        let location = response
            .headers()
            .get(axum::http::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .expect("redirect location");
        assert!(location.contains("/oauth-consent?"));

        let code_count = db
            .collection::<AuthorizationCode>(AUTH_CODES)
            .count_documents(doc! { "client_id": client_id, "user_id": &user_id })
            .await
            .expect("count authorization codes");
        assert_eq!(code_count, 0);
    }

    #[tokio::test]
    async fn authorize_inner_prompt_none_legacy_consent_returns_consent_required() {
        let Some(db) = connect_test_database("oauth_legacy_consent_prompt_none").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let client_id = "legacy-consent-prompt-none-client";

        insert_person_user(&db, &user_id).await;
        insert_public_client(&db, client_id, "openid").await;
        insert_legacy_consent(&db, &user_id, client_id, "openid").await;

        let params = AuthorizeQuery {
            service_access_mode: None,
            include_granted_scopes: false,
            requested_service_ids: Vec::new(),
            incremental_consent: None,
            machine_approval_request_id: None,
            consent_request_iat: None,
            consent_request_fence: None,
            response_type: "code".to_string(),
            client_id: client_id.to_string(),
            redirect_uri: "http://localhost/callback".to_string(),
            scope: Some("openid".to_string()),
            state: Some("state-1".to_string()),
            code_challenge: Some("challenge".to_string()),
            code_challenge_method: Some("S256".to_string()),
            nonce: None,
            external_subject_platform: None,
            external_subject_tenant: None,
            external_subject_external_user_id: None,
            binding_grant_id: None,
            prompt: Some("none".to_string()),
            request_uri: None,
            resource: Vec::new(),
        };

        let response = authorize_inner(
            &state,
            OptionalAuthUser(Some(crate::test_utils::test_auth_user(&user_id))),
            &params,
            true,
            None,
        )
        .await
        .expect("prompt=none returns OAuth error redirect");

        assert_eq!(response.status(), StatusCode::FOUND);
        let location = response
            .headers()
            .get(axum::http::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .expect("redirect location");
        assert!(location.contains("error=consent_required"));
    }

    #[tokio::test]
    async fn authorize_inner_explicit_all_services_consent_issues_code() {
        let Some(db) = connect_test_database("oauth_explicit_all_services_consent").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let client_id = "explicit-all-services-client";

        insert_person_user(&db, &user_id).await;
        insert_public_client(&db, client_id, "openid").await;
        let consent =
            consent_service::grant_consent_with_services(&db, &user_id, client_id, "openid", None)
                .await
                .expect("grant explicit unrestricted consent");

        let params = AuthorizeQuery {
            service_access_mode: None,
            include_granted_scopes: false,
            requested_service_ids: Vec::new(),
            incremental_consent: None,
            machine_approval_request_id: None,
            consent_request_iat: None,
            consent_request_fence: None,
            response_type: "code".to_string(),
            client_id: client_id.to_string(),
            redirect_uri: "http://localhost/callback".to_string(),
            scope: Some("openid".to_string()),
            state: Some("state-1".to_string()),
            code_challenge: Some("challenge".to_string()),
            code_challenge_method: Some("S256".to_string()),
            nonce: None,
            external_subject_platform: None,
            external_subject_tenant: None,
            external_subject_external_user_id: None,
            binding_grant_id: None,
            prompt: None,
            request_uri: None,
            resource: Vec::new(),
        };

        consent_service::record_reviewed_redirect(&db, &consent, &params.redirect_uri)
            .await
            .unwrap();
        let _response = authorize_inner(
            &state,
            OptionalAuthUser(Some(crate::test_utils::test_auth_user(&user_id))),
            &params,
            true,
            None,
        )
        .await
        .expect("explicit unrestricted consent issues code");

        let stored = db
            .collection::<AuthorizationCode>(AUTH_CODES)
            .find_one(doc! { "client_id": client_id, "user_id": &user_id })
            .await
            .expect("query authorization code")
            .expect("authorization code exists");
        assert!(stored.allow_all_services);
        assert!(stored.allowed_service_ids.is_empty());
    }

    #[tokio::test]
    async fn authorize_inner_allow_all_consent_silently_narrows_requested_resource() {
        let Some(db) = connect_test_database("oauth_all_services_resource_narrowing").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let client_id = "all-services-resource-narrowing-client";
        let service_a = insert_user_service(&db, &user_id, "svc-a").await;

        insert_person_user(&db, &user_id).await;
        insert_public_client(&db, client_id, "openid").await;
        let consent =
            consent_service::grant_consent_with_services(&db, &user_id, client_id, "openid", None)
                .await
                .expect("grant explicit unrestricted consent");

        let params = AuthorizeQuery {
            service_access_mode: None,
            include_granted_scopes: false,
            requested_service_ids: Vec::new(),
            incremental_consent: None,
            machine_approval_request_id: None,
            consent_request_iat: None,
            consent_request_fence: None,
            response_type: "code".to_string(),
            client_id: client_id.to_string(),
            redirect_uri: "https://app.example/callback".to_string(),
            scope: Some("openid".to_string()),
            state: Some("state-1".to_string()),
            code_challenge: Some("challenge".to_string()),
            code_challenge_method: Some("S256".to_string()),
            nonce: None,
            external_subject_platform: None,
            external_subject_tenant: None,
            external_subject_external_user_id: None,
            binding_grant_id: None,
            prompt: None,
            request_uri: None,
            resource: vec![resource_uri("svc-a")],
        };

        consent_service::record_reviewed_redirect(&db, &consent, &params.redirect_uri)
            .await
            .unwrap();
        let response = authorize_inner(
            &state,
            OptionalAuthUser(Some(crate::test_utils::test_auth_user(&user_id))),
            &params,
            true,
            None,
        )
        .await
        .expect("allow-all consent issues narrowed resource code silently");

        assert_eq!(response.status(), StatusCode::FOUND);
        let location = response
            .headers()
            .get(axum::http::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .expect("redirect location");
        assert!(location.starts_with("https://app.example/callback?code="));

        let stored = db
            .collection::<AuthorizationCode>(AUTH_CODES)
            .find_one(doc! { "client_id": client_id, "user_id": &user_id })
            .await
            .expect("query authorization code")
            .expect("authorization code exists");
        assert!(!stored.allow_all_services);
        assert_eq!(stored.allowed_service_ids, vec![service_a.id]);
        assert_eq!(stored.resource_uris, vec![resource_uri("svc-a")]);
    }

    #[tokio::test]
    async fn authorize_decision_empty_selection_stores_explicit_zero_service_grant() {
        let Some(db) = connect_test_database("oauth_consent_empty_service_selection").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let client_id = "empty-service-selection-client";

        insert_person_user(&db, &user_id).await;
        insert_public_client(&db, client_id, "openid").await;

        let params = AuthorizeQuery {
            service_access_mode: None,
            include_granted_scopes: false,
            requested_service_ids: Vec::new(),
            incremental_consent: None,
            machine_approval_request_id: None,
            consent_request_iat: None,
            consent_request_fence: None,
            response_type: "code".to_string(),
            client_id: client_id.to_string(),
            redirect_uri: "http://localhost/callback".to_string(),
            scope: Some("openid".to_string()),
            state: Some("state-1".to_string()),
            code_challenge: Some("challenge".to_string()),
            code_challenge_method: Some("S256".to_string()),
            nonce: None,
            external_subject_platform: None,
            external_subject_tenant: None,
            external_subject_external_user_id: None,
            binding_grant_id: None,
            prompt: None,
            request_uri: None,
            resource: Vec::new(),
        };
        let consent_request = sign_consent_request(&state, &user_id, &params, "openid")
            .expect("sign consent request");

        for write_access in ["none", "selected"] {
            let stale_form: ConsentDecisionForm = serde_json::from_value(serde_json::json!({
                "response_type": "code", "client_id": client_id,
                "redirect_uri": params.redirect_uri, "decision": "allow",
                "allow_all_services": true, "write_access": write_access,
                "consent_request": consent_request,
            }))
            .unwrap();
            let error = authorize_decision(
                State(state.clone()),
                OptionalAuthUser(Some(crate::test_utils::test_auth_user(&user_id))),
                TelemetryContext::default(),
                Form(stale_form),
            )
            .await
            .expect_err("stale read-only controls must not grant full access");
            assert!(
                matches!(error, AppError::BadRequest(message) if message.contains("Read-only service access"))
            );
            assert_eq!(
                db.collection::<Consent>(crate::models::consent::COLLECTION_NAME)
                    .count_documents(doc! { "user_id": &user_id })
                    .await
                    .unwrap(),
                0
            );
            assert_eq!(
                db.collection::<AuthorizationCode>(AUTH_CODES)
                    .count_documents(doc! { "user_id": &user_id })
                    .await
                    .unwrap(),
                0
            );
        }

        let response = authorize_decision(
            State(state),
            OptionalAuthUser(Some(crate::test_utils::test_auth_user(&user_id))),
            TelemetryContext::default(),
            Form(ConsentDecisionForm {
                write_access: None,
                service_access_mode: None,
                requested_service_ids: Vec::new(),
                response_type: "code".to_string(),
                client_id: client_id.to_string(),
                redirect_uri: "http://localhost/callback".to_string(),
                scope: Some("openid".to_string()),
                state: Some("state-1".to_string()),
                code_challenge: Some("challenge".to_string()),
                code_challenge_method: Some("S256".to_string()),
                nonce: None,
                external_subject_platform: None,
                external_subject_tenant: None,
                external_subject_external_user_id: None,
                binding_grant_id: None,
                prompt: None,
                allow_all_services: false,
                allowed_service_ids: Vec::new(),
                consent_request: Some(consent_request),
                resource: Vec::new(),
                decision: "allow".to_string(),
                browser_form: false,
            }),
        )
        .await
        .expect("approve consent");

        assert_eq!(response.status(), StatusCode::OK);

        let consent = db
            .collection::<Consent>(crate::models::consent::COLLECTION_NAME)
            .find_one(doc! { "client_id": client_id, "user_id": &user_id })
            .await
            .expect("query consent")
            .expect("consent exists");
        assert!(!consent.allow_all_services);
        assert_eq!(consent.allowed_service_ids, Some(Vec::new()));

        let stored = db
            .collection::<AuthorizationCode>(AUTH_CODES)
            .find_one(doc! { "client_id": client_id, "user_id": &user_id })
            .await
            .expect("query authorization code")
            .expect("authorization code exists");
        assert!(!stored.allow_all_services);
        assert!(stored.allowed_service_ids.is_empty());
    }

    #[tokio::test]
    async fn register_client_persists_requested_broker_scope() {
        let Some(db) = connect_test_database("oauth_dcr_broker_scope").await else {
            return;
        };
        let state = test_app_state(db.clone());

        let (status, Json(response)) = register_client_inner(
            &state,
            RegisterClientRequest {
                client_id: None,
                client_name: Some("Aevatar".to_string()),
                redirect_uris: Some(vec!["http://localhost/callback".to_string()]),
                grant_types: None,
                response_types: None,
                token_endpoint_auth_method: Some("none".to_string()),
                scope: Some(format!("openid {BROKER_BINDING_SCOPE}")),
            },
        )
        .await
        .expect("register client");

        assert_eq!(status, StatusCode::CREATED);
        assert!(
            response
                .scope
                .split_whitespace()
                .any(|s| s == BROKER_BINDING_SCOPE)
        );

        let client = db
            .collection::<OauthClient>(OAUTH_CLIENTS)
            .find_one(doc! { "_id": &response.client_id })
            .await
            .expect("query client")
            .expect("client exists");
        assert_eq!(client.allowed_scopes, response.scope);
        assert!(oauth_broker_service::is_broker_client_with_policy(
            &client, false
        ));
    }

    #[tokio::test]
    async fn register_client_default_scopes_include_offline_access_with_defaulted_provenance() {
        let Some(db) = connect_test_database("oauth_dcr_default_offline_access").await else {
            return;
        };
        let state = test_app_state(db.clone());

        let (status, Json(response)) = register_client_inner(
            &state,
            RegisterClientRequest {
                client_id: None,
                client_name: Some("MCP Client".to_string()),
                redirect_uris: Some(vec!["http://localhost/callback".to_string()]),
                grant_types: None,
                response_types: None,
                token_endpoint_auth_method: Some("none".to_string()),
                scope: None,
            },
        )
        .await
        .expect("register client");

        assert_eq!(status, StatusCode::CREATED);
        let client = db
            .collection::<OauthClient>(OAUTH_CLIENTS)
            .find_one(doc! { "_id": &response.client_id })
            .await
            .expect("query client")
            .expect("client exists");
        assert!(
            client
                .allowed_scopes
                .split_whitespace()
                .any(|s| s == oauth_client_service::OFFLINE_ACCESS_SCOPE),
            "defaulted DCR client must be granted offline_access (NyxID#1222); got: {}",
            client.allowed_scopes
        );
        assert_eq!(
            client.scope_provenance,
            crate::models::oauth_client::ScopeProvenance::Defaulted
        );
        // The user-visible repro: authorize resolving offline_access succeeds.
        oauth_service::resolve_authorize_scope(
            Some("openid profile email offline_access"),
            &client.allowed_scopes,
        )
        .expect("offline_access must resolve for defaulted DCR clients");
    }

    #[tokio::test]
    async fn register_client_explicit_narrow_scope_stays_narrow_with_explicit_provenance() {
        let Some(db) = connect_test_database("oauth_dcr_explicit_narrow").await else {
            return;
        };
        let state = test_app_state(db.clone());

        let (status, Json(response)) = register_client_inner(
            &state,
            RegisterClientRequest {
                client_id: None,
                client_name: Some("Narrow Client".to_string()),
                redirect_uris: Some(vec!["http://localhost/callback".to_string()]),
                grant_types: None,
                response_types: None,
                token_endpoint_auth_method: Some("none".to_string()),
                scope: Some("openid email".to_string()),
            },
        )
        .await
        .expect("register client");

        assert_eq!(status, StatusCode::CREATED);
        let client = db
            .collection::<OauthClient>(OAUTH_CLIENTS)
            .find_one(doc! { "_id": &response.client_id })
            .await
            .expect("query client")
            .expect("client exists");
        assert_eq!(client.allowed_scopes, "openid email");
        assert_eq!(
            client.scope_provenance,
            crate::models::oauth_client::ScopeProvenance::Explicit
        );
        // Least privilege preserved: offline_access was not requested at
        // registration, so authorize must still reject it.
        assert!(
            oauth_service::resolve_authorize_scope(
                Some("openid offline_access"),
                &client.allowed_scopes,
            )
            .is_err(),
            "explicitly narrow client must not gain offline_access"
        );
    }

    #[tokio::test]
    async fn register_client_rejects_broker_scope_when_admin_capability_required() {
        let Some(db) = connect_test_database("oauth_dcr_broker_scope_strict").await else {
            return;
        };
        let mut config = crate::test_utils::test_app_config();
        config.broker_require_admin_capability = true;
        let state = test_app_state_with_config(db, config);

        let err = register_client_inner(
            &state,
            RegisterClientRequest {
                client_id: None,
                client_name: Some("Aevatar".to_string()),
                redirect_uris: Some(vec!["http://localhost/callback".to_string()]),
                grant_types: None,
                response_types: None,
                token_endpoint_auth_method: Some("none".to_string()),
                scope: Some(format!("openid {BROKER_BINDING_SCOPE}")),
            },
        )
        .await
        .expect_err("strict DCR rejects broker scope");

        assert_eq!(err.error, "invalid_client_metadata");
        assert_eq!(err.reason, "broker_scope_requires_admin");
    }

    #[tokio::test]
    async fn register_client_accepts_offline_access_with_broker_scope() {
        let Some(db) = connect_test_database("oauth_dcr_broker_offline").await else {
            return;
        };
        let state = test_app_state(db.clone());

        let (status, Json(response)) = register_client_inner(
            &state,
            RegisterClientRequest {
                client_id: None,
                client_name: Some("Aevatar".to_string()),
                redirect_uris: Some(vec!["http://localhost/callback".to_string()]),
                grant_types: None,
                response_types: None,
                token_endpoint_auth_method: Some("none".to_string()),
                scope: Some(format!(
                    "openid offline_access proxy {BROKER_BINDING_SCOPE}"
                )),
            },
        )
        .await
        .expect("register client");

        assert_eq!(status, StatusCode::CREATED);
        let scopes: Vec<&str> = response.scope.split_whitespace().collect();
        assert!(scopes.contains(&"offline_access"));
        assert!(scopes.contains(&BROKER_BINDING_SCOPE));
        let client = db
            .collection::<OauthClient>(OAUTH_CLIENTS)
            .find_one(doc! { "_id": &response.client_id })
            .await
            .expect("query client")
            .expect("client exists");
        assert_eq!(client.allowed_scopes, response.scope);
    }

    mod issuer_tests;

    struct BrokerCodeFixture {
        state: AppState,
        control: mongodb::Database,
        app_name: String,
        client_id: String,
        commands: std::sync::Arc<std::sync::Mutex<Vec<mongodb::bson::Document>>>,
    }

    impl BrokerCodeFixture {
        async fn new(broker_scope: bool, admin_provisioned: bool) -> Self {
            use mongodb::event::command::CommandEvent;
            let control =
                crate::test_utils::connect_transaction_test_database("broker_code_policy").await;
            let commands = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen = commands.clone();
            let db_name = control.name().to_string();
            let app_name = format!("broker-code-{}", Uuid::new_v4());
            let mut options = mongodb::options::ClientOptions::parse(
                std::env::var("NYXID_TEST_DATABASE_URL").unwrap(),
            )
            .await
            .unwrap();
            options.app_name = Some(app_name.clone());
            options.command_event_handler =
                Some(mongodb::event::EventHandler::callback(move |event| {
                    if let CommandEvent::Started(event) = event
                        && event.db == db_name
                    {
                        seen.lock().unwrap().push(event.command);
                    }
                }));
            let client = mongodb::Client::with_options(options).unwrap();
            let state = test_app_state(client.database(control.name()));
            let client_id = Uuid::new_v4().to_string();
            let user_id = Uuid::new_v4().to_string();
            let scope = if broker_scope {
                format!("openid profile {BROKER_BINDING_SCOPE}")
            } else {
                "openid profile".to_string()
            };
            insert_person_user(&control, &user_id).await;
            insert_public_client(&control, &client_id, &scope).await;
            if admin_provisioned {
                control
                    .collection::<OauthClient>(OAUTH_CLIENTS)
                    .update_one(
                        doc! {"_id": &client_id},
                        doc! {"$set": {"broker_capability_enabled": true}},
                    )
                    .await
                    .unwrap();
            }
            for code in ["fresh-code", "stale-code"] {
                insert_authorization_code(&control, code, &client_id, &user_id, &scope).await;
            }
            Self {
                state,
                control,
                app_name,
                client_id,
                commands,
            }
        }

        async fn fail_policy_reads(&self) {
            self.state.broker_policy.write().unwrap().verified_at =
                tokio::time::Instant::now() - crate::BROKER_POLICY_MAX_AGE;
            self.control.client().database("admin").run_command(doc! {
                "configureFailPoint": "failCommand", "mode": "alwaysOn",
                "data": {"failCommands": ["find"], "appName": &self.app_name,
                    "namespace": format!("{}.platform_settings", self.control.name()), "errorCode": 13}
            }).await.unwrap();
            // Prove only the named policy read fails before measuring the handler.
            assert!(
                crate::services::platform_settings_service::load_broker_policy(
                    &self.state.db,
                    &self.state.config
                )
                .await
                .is_err()
            );
            self.commands.lock().unwrap().clear();
        }

        async fn recover_policy_reads(&self) {
            self.control
                .client()
                .database("admin")
                .run_command(doc! {
                    "configureFailPoint": "failCommand", "mode": "off"
                })
                .await
                .unwrap();
        }

        async fn exchange(&self, code: &str, sender_constrained: bool) -> Response {
            let mut headers = HeaderMap::new();
            if sender_constrained {
                let (key, jwk) = crate::crypto::dpop::test_dpop_keypair();
                let htu = crate::crypto::dpop::htu_from_base_and_path(
                    &self.state.config.base_url,
                    "/oauth/token",
                )
                .unwrap();
                headers.insert(
                    "dpop",
                    sign_test_dpop_proof(&key, &jwk, &htu).parse().unwrap(),
                );
            }
            let request = serde_json::from_value(serde_json::json!({
                "grant_type": "authorization_code", "code": code,
                "client_id": self.client_id, "redirect_uri": "http://localhost/callback"
            }))
            .unwrap();
            token(
                AuditIp(None),
                State(self.state.clone()),
                None,
                TelemetryContext::default(),
                headers,
                Form(request),
            )
            .await
        }

        fn command_counts(&self) -> (usize, usize) {
            let commands = self.commands.lock().unwrap();
            (
                commands.len(),
                commands
                    .iter()
                    .filter(|cmd| cmd.get_str("find") == Ok("platform_settings"))
                    .count(),
            )
        }

        async fn assert_code_unused(&self) {
            let row = self.control.collection::<AuthorizationCode>(AUTH_CODES).find_one(doc! {
                "code_hash": crate::crypto::token::hash_token("stale-code"), "client_id": &self.client_id
            }).await.unwrap().unwrap();
            assert!(!row.used, "authority uncertainty must not consume the code");
            assert_eq!(
                self.control
                    .collection::<RefreshToken>(REFRESH_TOKENS)
                    .count_documents(doc! {"client_id": &self.client_id})
                    .await
                    .unwrap(),
                0
            );
        }
    }

    async fn assert_broker_authority_retryable(response: Response) {
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers().get("retry-after").unwrap(), "1");
        let body = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["error"], "temporarily_unavailable");
        assert_eq!(body["error_code"], 12900);
    }

    #[tokio::test]
    async fn round3_non_broker_code_ignores_stale_policy_without_extra_commands() {
        Box::pin(async {
            let _guard = crate::tests::BROKER_FAILPOINT.lock().await;
            let fixture = BrokerCodeFixture::new(false, false).await;
            fixture.commands.lock().unwrap().clear();
            let fresh = fixture.exchange("fresh-code", false).await;
            assert_eq!(fresh.status(), StatusCode::OK);
            let fresh_counts = fixture.command_counts();
            fixture.fail_policy_reads().await;
            let stale = fixture.exchange("stale-code", false).await;
            let stale_counts = fixture.command_counts();
            fixture.recover_policy_reads().await;
            eprintln!("non-broker code commands: fresh={fresh_counts:?}, stale={stale_counts:?} (total, policy reads)");
            assert_eq!(stale.status(), StatusCode::OK, "non-broker sign-in cannot depend on broker policy");
            assert_eq!(fresh_counts, stale_counts, "stale non-broker flow adds no commands");
            assert_eq!(stale_counts.1, 0);
            fixture.control.drop().await.unwrap();
        }).await;
    }

    #[tokio::test]
    async fn round3_scope_only_broker_code_retries_after_policy_recovers() {
        Box::pin(async {
            let _guard = crate::tests::BROKER_FAILPOINT.lock().await;
            let fixture = BrokerCodeFixture::new(true, false).await;
            fixture.fail_policy_reads().await;
            let response = fixture.exchange("stale-code", true).await;
            fixture.recover_policy_reads().await;
            assert_broker_authority_retryable(response).await;
            assert_eq!(fixture.command_counts().1, 1);
            fixture.assert_code_unused().await;
            assert_eq!(
                fixture.exchange("stale-code", true).await.status(),
                StatusCode::OK
            );
            fixture.control.drop().await.unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn round3_admin_sender_constrained_broker_code_ignores_stale_policy() {
        Box::pin(async {
            let _guard = crate::tests::BROKER_FAILPOINT.lock().await;
            let fixture = BrokerCodeFixture::new(false, true).await;
            fixture.fail_policy_reads().await;
            let response = fixture.exchange("stale-code", true).await;
            let counts = fixture.command_counts();
            fixture.recover_policy_reads().await;
            assert_eq!(
                response.status(),
                StatusCode::OK,
                "a client satisfying both strict gates needs no policy read"
            );
            assert_eq!(counts.1, 0);
            let body = axum::body::to_bytes(response.into_body(), 16384)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["token_type"], "DPoP");
            assert!(body["binding_id"].as_str().is_some());
            fixture.control.drop().await.unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn round3_unconstrained_broker_code_retries_after_policy_recovers() {
        Box::pin(async {
            let _guard = crate::tests::BROKER_FAILPOINT.lock().await;
            let fixture = BrokerCodeFixture::new(false, true).await;
            fixture.fail_policy_reads().await;
            let response = fixture.exchange("stale-code", false).await;
            fixture.recover_policy_reads().await;
            assert_broker_authority_retryable(response).await;
            assert_eq!(fixture.command_counts().1, 1);
            fixture.assert_code_unused().await;
            assert_eq!(
                fixture.exchange("stale-code", false).await.status(),
                StatusCode::OK
            );
            fixture.control.drop().await.unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn broker_authorization_code_with_offline_access_returns_refresh_token_and_binding() {
        let Some(db) = connect_test_database("oauth_broker_offline_token").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let client_id = "public-broker-offline-token";
        let user_id = Uuid::new_v4().to_string();
        let scope = format!("openid profile offline_access proxy {BROKER_BINDING_SCOPE}");
        let code = "broker-offline-code";

        insert_person_user(&db, &user_id).await;
        insert_public_client(&db, client_id, &scope).await;
        insert_authorization_code(&db, code, client_id, &user_id, &scope).await;

        let Json(response) = token_inner(
            None,
            &state,
            &TelemetryContext::default(),
            &HeaderMap::new(),
            TokenRequest {
                grant_type: "authorization_code".to_string(),
                code: Some(code.to_string().into()),
                redirect_uri: Some("http://localhost/callback".to_string()),
                client_id: Some(client_id.to_string()),
                client_secret: None,
                code_verifier: None,
                refresh_token: None,
                subject_token: None,
                subject_token_type: None,
                scope: None,
                provider: None,
                resource: Vec::new(),
                allowed_service_ids: Vec::new(),
                allow_all_services: None,
                allowed_node_ids: Vec::new(),
                allow_all_nodes: None,
            },
        )
        .await
        .expect("exchange authorization code");

        assert_eq!(response.token_type, "Bearer");
        assert_eq!(
            response.expires_in,
            oauth_broker_service::BROKER_ACCESS_TTL_SECS
        );
        assert_eq!(response.scope.as_deref(), Some(scope.as_str()));
        let refresh_token = response.refresh_token.expect("refresh_token returned");
        let binding_id = response.binding_id.expect("binding_id returned");
        assert!(!refresh_token.is_empty());
        assert!(!binding_id.is_empty());

        let refresh_claims = jwt::verify_token(&state.jwt_keys, &state.config, &refresh_token)
            .expect("client refresh token verifies");
        let binding = load_binding(&db, &binding_id).await;
        assert_ne!(
            refresh_claims.jti, binding.refresh_token_jti,
            "client refresh token and broker binding must not share rotation state"
        );

        let refresh_count = db
            .collection::<RefreshToken>(REFRESH_TOKENS)
            .count_documents(doc! { "client_id": client_id, "user_id": &user_id, "revoked": false })
            .await
            .expect("count refresh tokens");
        assert_eq!(refresh_count, 2);

        let Json(refreshed) = token_inner(
            None,
            &state,
            &TelemetryContext::default(),
            &HeaderMap::new(),
            TokenRequest {
                grant_type: "refresh_token".to_string(),
                code: None,
                redirect_uri: None,
                client_id: Some(client_id.into()),
                client_secret: None,
                code_verifier: None,
                refresh_token: Some(refresh_token.into()),
                subject_token: None,
                subject_token_type: None,
                scope: None,
                provider: None,
                resource: Vec::new(),
                allowed_service_ids: Vec::new(),
                allow_all_services: None,
                allowed_node_ids: Vec::new(),
                allow_all_nodes: None,
            },
        )
        .await
        .expect("refresh returned token");
        assert!(!refreshed.access_token.is_empty());
        let rotated_refresh_token = refreshed
            .refresh_token
            .expect("rotated refresh_token returned");

        let Json(refreshed_again) = token_inner(
            None,
            &state,
            &TelemetryContext::default(),
            &HeaderMap::new(),
            TokenRequest {
                grant_type: "refresh_token".to_string(),
                code: None,
                redirect_uri: None,
                client_id: Some(client_id.into()),
                client_secret: None,
                code_verifier: None,
                refresh_token: Some(rotated_refresh_token.into()),
                subject_token: None,
                subject_token_type: None,
                scope: None,
                provider: None,
                resource: Vec::new(),
                allowed_service_ids: Vec::new(),
                allow_all_services: None,
                allowed_node_ids: Vec::new(),
                allow_all_nodes: None,
            },
        )
        .await
        .expect("refresh rotated token");
        assert!(!refreshed_again.access_token.is_empty());
        assert!(refreshed_again.refresh_token.is_some());

        let Json(binding_exchange) = token_inner(
            None,
            &state,
            &TelemetryContext::default(),
            &HeaderMap::new(),
            TokenRequest {
                grant_type: "urn:ietf:params:oauth:grant-type:token-exchange".to_string(),
                code: None,
                redirect_uri: None,
                client_id: Some(client_id.to_string()),
                client_secret: None,
                code_verifier: None,
                refresh_token: None,
                subject_token: Some(binding_id.into()),
                subject_token_type: Some(
                    oauth_broker_service::BROKER_SUBJECT_TOKEN_TYPE.to_string(),
                ),
                scope: Some("openid".to_string()),
                provider: None,
                resource: Vec::new(),
                allowed_service_ids: Vec::new(),
                allow_all_services: None,
                allowed_node_ids: Vec::new(),
                allow_all_nodes: None,
            },
        )
        .await
        .expect("exchange binding after client refresh");
        assert_eq!(binding_exchange.token_type, "Bearer");
        assert!(!binding_exchange.access_token.is_empty());
        assert_eq!(binding_exchange.scope.as_deref(), Some("openid"));
    }

    #[tokio::test]
    async fn broker_resource_flow_authorize_consent_code_and_binding_exchange_is_end_to_end() {
        let Some(db) = connect_test_database("oauth_broker_resource_e2e").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let client_id = "aevatar-broker-resource-e2e";
        let user_id = Uuid::new_v4().to_string();
        let scope = format!("openid profile offline_access proxy {BROKER_BINDING_SCOPE}");
        let redirect_uri = "https://app.example/callback";
        let verifier = "aevatar-nyxid-broker-resource-e2e-verifier-0123456789";
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(verifier.as_bytes()));
        let external_subject = ExternalSubjectRef {
            platform: "lark".to_string(),
            tenant: Some("tenant-e2e".to_string()),
            external_user_id: "sender-e2e".to_string(),
        };

        insert_person_user(&db, &user_id).await;
        insert_public_client(&db, client_id, &scope).await;
        let services = [
            insert_user_service(&db, &user_id, "aevatar").await,
            insert_user_service(&db, &user_id, "chrono-llm-public").await,
            insert_user_service(&db, &user_id, "ornn-api").await,
        ];
        let resources = services
            .iter()
            .map(|service| resource_uri(&service.slug))
            .collect::<Vec<_>>();
        let service_ids = services
            .iter()
            .map(|service| service.id.clone())
            .collect::<Vec<_>>();
        let params = AuthorizeQuery {
            service_access_mode: None,
            include_granted_scopes: false,
            requested_service_ids: Vec::new(),
            incremental_consent: None,
            machine_approval_request_id: None,
            consent_request_iat: None,
            consent_request_fence: None,
            response_type: "code".to_string(),
            client_id: client_id.to_string(),
            redirect_uri: redirect_uri.to_string(),
            scope: Some(scope.clone()),
            state: Some("aevatar-state-e2e".to_string()),
            code_challenge: Some(challenge.clone()),
            code_challenge_method: Some("S256".to_string()),
            nonce: Some("nonce-e2e".to_string()),
            external_subject_platform: Some(external_subject.platform.clone()),
            external_subject_tenant: external_subject.tenant.clone(),
            external_subject_external_user_id: Some(external_subject.external_user_id.clone()),
            binding_grant_id: None,
            prompt: Some("consent".to_string()),
            request_uri: None,
            resource: resources.clone(),
        };

        let consent_redirect = authorize_inner(
            &state,
            OptionalAuthUser(Some(crate::test_utils::test_auth_user(&user_id))),
            &params,
            true,
            Some(&external_subject),
        )
        .await
        .expect("authorize redirects to consent");
        assert_eq!(consent_redirect.status(), StatusCode::FOUND);
        let consent_url = consent_redirect
            .headers()
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .expect("consent redirect location");
        let parsed_consent_url = url::Url::parse(consent_url).expect("parse consent URL");
        let consent_request = parsed_consent_url
            .query_pairs()
            .find_map(|(key, value)| (key == "consent_request").then(|| value.into_owned()))
            .expect("signed consent request");
        let required_ids = parsed_consent_url
            .query_pairs()
            .filter_map(|(key, value)| (key == "required_service_ids").then(|| value.into_owned()))
            .collect::<Vec<_>>();
        assert_eq!(required_ids, service_ids);

        let code_redirect = authorize_decision(
            State(state.clone()),
            OptionalAuthUser(Some(crate::test_utils::test_auth_user(&user_id))),
            TelemetryContext::default(),
            Form(ConsentDecisionForm {
                write_access: None,
                service_access_mode: None,
                requested_service_ids: Vec::new(),
                response_type: params.response_type.clone(),
                client_id: params.client_id.clone(),
                redirect_uri: params.redirect_uri.clone(),
                scope: params.scope.clone(),
                state: params.state.clone(),
                code_challenge: params.code_challenge.clone(),
                code_challenge_method: params.code_challenge_method.clone(),
                nonce: params.nonce.clone(),
                external_subject_platform: params.external_subject_platform.clone(),
                external_subject_tenant: params.external_subject_tenant.clone(),
                external_subject_external_user_id: params.external_subject_external_user_id.clone(),
                binding_grant_id: None,
                prompt: params.prompt.clone(),
                allow_all_services: false,
                allowed_service_ids: service_ids.clone(),
                consent_request: Some(consent_request),
                resource: resources.clone(),
                decision: "allow".to_string(),
                browser_form: false,
            }),
        )
        .await
        .expect("approve required resources");
        assert_eq!(code_redirect.status(), StatusCode::FOUND);
        let callback_url = code_redirect
            .headers()
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .expect("authorization code callback");
        let code = url::Url::parse(callback_url)
            .expect("parse callback URL")
            .query_pairs()
            .find_map(|(key, value)| (key == "code").then(|| value.into_owned()))
            .expect("authorization code");

        let Json(code_exchange) = token_inner(
            None,
            &state,
            &TelemetryContext::default(),
            &HeaderMap::new(),
            TokenRequest {
                grant_type: "authorization_code".to_string(),
                code: Some(code.into()),
                redirect_uri: Some(redirect_uri.to_string()),
                client_id: Some(client_id.to_string()),
                client_secret: None,
                code_verifier: Some(verifier.to_string().into()),
                refresh_token: None,
                subject_token: None,
                subject_token_type: None,
                scope: None,
                provider: None,
                resource: resources.clone(),
                allowed_service_ids: Vec::new(),
                allow_all_services: None,
                allowed_node_ids: Vec::new(),
                allow_all_nodes: None,
            },
        )
        .await
        .expect("exchange authorization code");
        assert_eq!(
            code_exchange.resource.as_deref(),
            Some(resources.as_slice())
        );
        let binding_id = code_exchange.binding_id.expect("new binding id");

        let Json(binding_exchange) = token_inner(
            None,
            &state,
            &TelemetryContext::default(),
            &HeaderMap::new(),
            TokenRequest {
                grant_type: "urn:ietf:params:oauth:grant-type:token-exchange".to_string(),
                code: None,
                redirect_uri: None,
                client_id: Some(client_id.to_string()),
                client_secret: None,
                code_verifier: None,
                refresh_token: None,
                subject_token: Some(binding_id.into()),
                subject_token_type: Some(
                    oauth_broker_service::BROKER_SUBJECT_TOKEN_TYPE.to_string(),
                ),
                scope: Some("proxy".to_string()),
                provider: None,
                resource: resources.clone(),
                allowed_service_ids: Vec::new(),
                allow_all_services: None,
                allowed_node_ids: Vec::new(),
                allow_all_nodes: None,
            },
        )
        .await
        .expect("exchange binding");
        let claims = jwt::verify_token(
            &state.jwt_keys,
            &state.config,
            &binding_exchange.access_token,
        )
        .expect("verify binding access token");
        assert_eq!(claims.resources.as_deref(), Some(resources.as_slice()));
        assert_eq!(
            claims.allowed_service_ids.as_deref(),
            Some(service_ids.as_slice())
        );
        assert_eq!(claims.allow_all_services, Some(false));
    }

    #[tokio::test]
    async fn broker_authorization_code_strict_unpinned_reject_leaves_no_refresh_token() {
        let Some(db) = connect_test_database("oauth_broker_strict_unpinned_no_refresh").await
        else {
            return;
        };
        let mut config = crate::test_utils::test_app_config();
        config.broker_require_sender_constraint = true;
        let state = test_app_state_with_config(db.clone(), config);
        let client_id = "public-broker-strict-unpinned";
        let user_id = Uuid::new_v4().to_string();
        let scope = format!("openid profile offline_access proxy {BROKER_BINDING_SCOPE}");
        let code = "broker-strict-unpinned-code";

        insert_person_user(&db, &user_id).await;
        insert_public_client(&db, client_id, &scope).await;
        insert_authorization_code(&db, code, client_id, &user_id, &scope).await;

        let err = token_inner(
            None,
            &state,
            &TelemetryContext::default(),
            &HeaderMap::new(),
            TokenRequest {
                grant_type: "authorization_code".to_string(),
                code: Some(code.to_string().into()),
                redirect_uri: Some("http://localhost/callback".to_string()),
                client_id: Some(client_id.to_string()),
                client_secret: None,
                code_verifier: None,
                refresh_token: None,
                subject_token: None,
                subject_token_type: None,
                scope: None,
                provider: None,
                resource: Vec::new(),
                allowed_service_ids: Vec::new(),
                allow_all_services: None,
                allowed_node_ids: Vec::new(),
                allow_all_nodes: None,
            },
        )
        .await
        .expect_err("strict broker binding create requires sender proof");

        assert!(
            matches!(err, AppError::ExternalTokenInvalid(message) if message == "invalid_grant")
        );

        let refresh_count = db
            .collection::<RefreshToken>(REFRESH_TOKENS)
            .count_documents(doc! { "client_id": client_id, "user_id": &user_id })
            .await
            .expect("count refresh tokens");
        assert_eq!(refresh_count, 0);

        let binding_count = db
            .collection::<OauthBrokerBinding>(OAUTH_BROKER_BINDINGS)
            .count_documents(doc! { "client_id": client_id, "user_id": &user_id })
            .await
            .expect("count bindings");
        assert_eq!(binding_count, 0);
    }

    #[tokio::test]
    async fn broker_authorization_code_pins_dpop_sender_constraint_on_binding() {
        let Some(db) = connect_test_database("oauth_broker_code_pins_dpop").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let client_id = "public-broker-dpop-code";
        let user_id = Uuid::new_v4().to_string();
        let scope = format!("openid profile {BROKER_BINDING_SCOPE}");
        let code = "broker-dpop-code";

        insert_person_user(&db, &user_id).await;
        insert_public_client(&db, client_id, &scope).await;
        insert_authorization_code(&db, code, client_id, &user_id, &scope).await;

        let (encoding_key, jwk) = crate::crypto::dpop::test_dpop_keypair();
        let htu =
            crate::crypto::dpop::htu_from_base_and_path(&state.config.base_url, "/oauth/token")
                .expect("token htu");
        let proof = sign_test_dpop_proof(&encoding_key, &jwk, &htu);
        let expected_jkt = crate::crypto::dpop::jwk_thumbprint(&jwk);
        let mut headers = HeaderMap::new();
        headers.insert("dpop", proof.parse().expect("dpop header value"));

        let Json(response) = token_inner(
            None,
            &state,
            &TelemetryContext::default(),
            &headers,
            TokenRequest {
                grant_type: "authorization_code".to_string(),
                code: Some(code.to_string().into()),
                redirect_uri: Some("http://localhost/callback".to_string()),
                client_id: Some(client_id.to_string()),
                client_secret: None,
                code_verifier: None,
                refresh_token: None,
                subject_token: None,
                subject_token_type: None,
                scope: None,
                provider: None,
                resource: Vec::new(),
                allowed_service_ids: Vec::new(),
                allow_all_services: None,
                allowed_node_ids: Vec::new(),
                allow_all_nodes: None,
            },
        )
        .await
        .expect("exchange authorization code with DPoP proof");

        assert_eq!(response.token_type, "DPoP");
        let binding_id = response.binding_id.expect("binding_id returned");
        let binding = load_binding(&db, &binding_id).await;
        let cnf = binding.cnf.expect("binding cnf");
        assert_eq!(cnf.jkt.as_deref(), Some(expected_jkt.as_str()));
        assert!(cnf.x5t_s256.is_none());
    }

    #[tokio::test]
    async fn register_client_drops_unknown_scope() {
        let Some(db) = connect_test_database("oauth_dcr_unknown_scope").await else {
            return;
        };
        let state = test_app_state(db);

        let result = register_client_inner(
            &state,
            RegisterClientRequest {
                client_id: None,
                client_name: Some("Bad Scope".to_string()),
                redirect_uris: Some(vec!["http://localhost/callback".to_string()]),
                grant_types: None,
                response_types: None,
                token_endpoint_auth_method: Some("none".to_string()),
                scope: Some("openid unknown_scope".to_string()),
            },
        )
        .await;

        let (_, Json(response)) = result.expect("unknown scope is filtered");
        assert_eq!(response.scope, "openid");
    }

    #[tokio::test]
    async fn register_client_without_scope_uses_default_mcp_scopes() {
        let Some(db) = connect_test_database("oauth_dcr_default_scope").await else {
            return;
        };
        let state = test_app_state(db);

        let (_status, Json(response)) = register_client_inner(
            &state,
            RegisterClientRequest {
                client_id: None,
                client_name: Some("Default Scope".to_string()),
                redirect_uris: Some(vec!["http://localhost/callback".to_string()]),
                grant_types: None,
                response_types: None,
                token_endpoint_auth_method: Some("none".to_string()),
                scope: None,
            },
        )
        .await
        .expect("register client");

        assert_eq!(
            response.scope,
            oauth_client_service::DEFAULT_MCP_ALLOWED_SCOPES
        );
    }

    #[tokio::test]
    async fn broker_token_exchange_accepts_public_client_without_secret() {
        let Some(db) = connect_test_database("oauth_broker_public_exchange").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let client_id = "public-broker-exchange";
        let raw_binding_id = crate::models::oauth_broker_binding::generate_binding_id();
        let user_id = Uuid::new_v4().to_string();
        insert_person_user(&db, &user_id).await;
        insert_public_client(
            &db,
            client_id,
            &format!("openid profile {BROKER_BINDING_SCOPE}"),
        )
        .await;
        insert_binding_for_client(
            &state,
            client_id,
            &raw_binding_id,
            &user_id,
            vec!["openid".to_string(), "profile".to_string()],
        )
        .await;

        let Json(response) = token_inner(
            None,
            &state,
            &TelemetryContext::default(),
            &HeaderMap::new(),
            TokenRequest {
                grant_type: "urn:ietf:params:oauth:grant-type:token-exchange".to_string(),
                code: None,
                redirect_uri: None,
                client_id: Some(client_id.to_string()),
                client_secret: None,
                code_verifier: None,
                refresh_token: None,
                subject_token: Some(raw_binding_id.into()),
                subject_token_type: Some(
                    oauth_broker_service::BROKER_SUBJECT_TOKEN_TYPE.to_string(),
                ),
                scope: Some("openid".to_string()),
                provider: None,
                resource: Vec::new(),
                allowed_service_ids: Vec::new(),
                allow_all_services: None,
                allowed_node_ids: Vec::new(),
                allow_all_nodes: None,
            },
        )
        .await
        .expect("exchange binding");

        assert_eq!(response.token_type, "Bearer");
        assert!(!response.access_token.is_empty());
        assert_eq!(response.scope.as_deref(), Some("openid"));
    }

    #[tokio::test]
    async fn delete_binding_accepts_public_client_id_without_secret_and_preserves_ownership() {
        let Some(db) = connect_test_database("oauth_broker_public_delete").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let client_id = "public-broker-delete";
        let other_client_id = "public-broker-delete-other";
        let raw_binding_id = crate::models::oauth_broker_binding::generate_binding_id();
        let other_raw_binding_id = crate::models::oauth_broker_binding::generate_binding_id();
        let user_id = Uuid::new_v4().to_string();
        insert_public_client(
            &db,
            client_id,
            &format!("openid profile {BROKER_BINDING_SCOPE}"),
        )
        .await;
        insert_public_client(
            &db,
            other_client_id,
            &format!("openid profile {BROKER_BINDING_SCOPE}"),
        )
        .await;
        insert_binding_for_client(
            &state,
            client_id,
            &raw_binding_id,
            &user_id,
            vec!["openid".to_string()],
        )
        .await;
        insert_binding_for_client(
            &state,
            client_id,
            &other_raw_binding_id,
            &user_id,
            vec!["openid".to_string()],
        )
        .await;

        let status = delete_binding(
            AuditIp(None),
            State(state.clone()),
            HeaderMap::new(),
            Path(raw_binding_id.clone()),
            Query(GetBindingQuery {
                client_id: Some(client_id.to_string()),
                client_secret: None,
            }),
        )
        .await;
        assert_eq!(status.unwrap(), StatusCode::NO_CONTENT);
        assert!(load_binding(&db, &raw_binding_id).await.revoked);

        let wrong_client_status = delete_binding(
            AuditIp(None),
            State(state),
            HeaderMap::new(),
            Path(other_raw_binding_id.clone()),
            Query(GetBindingQuery {
                client_id: Some(other_client_id.to_string()),
                client_secret: None,
            }),
        )
        .await;
        assert_eq!(wrong_client_status.unwrap(), StatusCode::NO_CONTENT);
        assert!(!load_binding(&db, &other_raw_binding_id).await.revoked);
    }

    #[test]
    fn oauth_error_response_maps_unsupported_grant_type() {
        let err = AppError::UnsupportedGrantType("magic_grant".to_string());
        let response = oauth_error_response(err);
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn oauth_mfa_challenge_has_oauth_error_shape_and_no_session_tokens() {
        let response = oauth_error_response(AppError::MfaRequired {
            session_token: "private-challenge".into(),
        });
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"], "mfa_required");
        assert_eq!(body["error_code"], 2002);
        assert_eq!(body["session_token"], "private-challenge");
        assert!(body.get("access_token").is_none());
        assert!(body.get("refresh_token").is_none());
    }

    #[test]
    fn oauth_error_response_maps_internal_error_without_leak() {
        let err = AppError::Internal("secret DB detail".to_string());
        let response = oauth_error_response(err);
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn parse_basic_client_credentials_returns_none_for_missing_header() {
        let headers = HeaderMap::new();
        let result = parse_basic_client_credentials(&headers).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn parse_basic_client_credentials_decodes_valid_basic() {
        let mut headers = HeaderMap::new();
        let encoded = base64::engine::general_purpose::STANDARD.encode("my_client:my_secret");
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Basic {encoded}").parse().unwrap(),
        );
        let (client_id, client_secret) = parse_basic_client_credentials(&headers).unwrap().unwrap();
        assert_eq!(client_id, "my_client");
        assert_eq!(client_secret.as_str(), "my_secret");
    }

    #[test]
    fn parse_basic_client_credentials_rejects_invalid_base64() {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            "Basic not!valid!base64!!!".parse().unwrap(),
        );
        let err = parse_basic_client_credentials(&headers);
        assert!(err.is_err());
    }

    #[test]
    fn client_credentials_from_basic_or_params_prefers_basic() {
        let basic = Some(("basic_id".to_string(), "basic_secret".to_string().into()));
        let result = client_credentials_from_basic_or_params(basic, None, None);
        assert_eq!(result.unwrap().0, "basic_id");
    }

    #[test]
    fn client_credentials_from_basic_or_params_rejects_conflicting_ids() {
        let basic = Some(("basic_id".to_string(), "basic_secret".to_string().into()));
        let result =
            client_credentials_from_basic_or_params(basic, Some("different_id".to_string()), None);
        assert!(result.is_none());
    }

    #[test]
    fn client_credentials_from_basic_or_params_falls_back_to_form() {
        let result = client_credentials_from_basic_or_params(
            None,
            Some("form_id".to_string()),
            Some("form_secret".to_string().into()),
        );
        let (id, secret) = result.unwrap();
        assert_eq!(id, "form_id");
        assert_eq!(secret.unwrap().as_str(), "form_secret");
    }

    #[test]
    fn client_credentials_from_basic_or_params_returns_none_for_empty() {
        let result = client_credentials_from_basic_or_params(None, None, None);
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn authorization_code_grant_reports_invalid_codes_as_invalid_grant() {
        let db = connect_test_database("oauth_code_grant_errors")
            .await
            .expect("MongoDB required for OAuth token handler tests");
        let state = test_app_state(db.clone());
        let client_id = Uuid::new_v4().to_string();
        insert_public_client(&db, &client_id, "openid").await;
        let now = Utc::now();
        for (code, used, expires_at, issuing_client) in [
            (
                "expired-code",
                false,
                now - Duration::minutes(1),
                client_id.as_str(),
            ),
            (
                "replayed-code",
                true,
                now + Duration::minutes(5),
                client_id.as_str(),
            ),
            (
                "other-client-code",
                false,
                now + Duration::minutes(5),
                "other-client",
            ),
        ] {
            db.collection::<AuthorizationCode>(AUTH_CODES)
                .insert_one(AuthorizationCode {
                    protected_consent: None,
                    incremental_consent: None,
                    id: Uuid::new_v4().to_string(),
                    code_hash: crate::crypto::token::hash_token(code),
                    client_id: issuing_client.to_string(),
                    user_id: Uuid::new_v4().to_string(),
                    redirect_uri: "https://app.example/callback".to_string(),
                    scope: "openid".to_string(),
                    code_challenge: None,
                    code_challenge_method: None,
                    nonce: None,
                    external_subject: None,
                    binding_grant_id: None,
                    resource_uris: Vec::new(),
                    allowed_service_ids: Vec::new(),
                    allow_all_services: false,
                    expires_at,
                    used,
                    created_at: now - Duration::minutes(10),
                })
                .await
                .expect("insert invalid authorization code fixture");
        }

        for (code, expected_error) in [
            (Some("unknown-code"), "invalid_grant"),
            (Some("expired-code"), "invalid_grant"),
            (Some("replayed-code"), "invalid_grant"),
            (Some("other-client-code"), "invalid_grant"),
            (None, "invalid_request"),
        ] {
            let request = serde_json::from_value::<TokenRequest>(serde_json::json!({
                "grant_type": "authorization_code",
                "client_id": client_id,
                "redirect_uri": "https://app.example/callback",
                "code": code,
            }))
            .expect("parse token request");
            let response = token(
                AuditIp(None),
                State(state.clone()),
                None,
                TelemetryContext::default(),
                HeaderMap::new(),
                Form(request),
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .expect("read token error response");
            let body: serde_json::Value =
                serde_json::from_slice(&bytes).expect("token error response is JSON");
            assert_eq!(body["error"], expected_error);
        }
    }

    #[tokio::test]
    async fn token_inner_rejects_missing_code_for_authorization_code() {
        let Some(db) = connect_test_database("oauth_ext_missing_code").await else {
            return;
        };
        let state = test_app_state(db);
        let err = token_inner(
            None,
            &state,
            &TelemetryContext::default(),
            &HeaderMap::new(),
            TokenRequest {
                grant_type: "authorization_code".to_string(),
                code: None,
                redirect_uri: Some("http://localhost/callback".to_string()),
                client_id: Some("test-client".to_string()),
                client_secret: None,
                code_verifier: None,
                refresh_token: None,
                subject_token: None,
                subject_token_type: None,
                scope: None,
                provider: None,
                resource: Vec::new(),
                allowed_service_ids: Vec::new(),
                allow_all_services: None,
                allowed_node_ids: Vec::new(),
                allow_all_nodes: None,
            },
        )
        .await
        .expect_err("should reject missing code");
        assert!(matches!(err, AppError::BadRequest(msg) if msg.contains("code")));
    }

    #[tokio::test]
    async fn token_inner_rejects_missing_refresh_token() {
        let Some(db) = connect_test_database("oauth_ext_missing_refresh").await else {
            return;
        };
        let state = test_app_state(db);
        let err = token_inner(
            None,
            &state,
            &TelemetryContext::default(),
            &HeaderMap::new(),
            TokenRequest {
                grant_type: "refresh_token".to_string(),
                code: None,
                redirect_uri: None,
                client_id: None,
                client_secret: None,
                code_verifier: None,
                refresh_token: None,
                subject_token: None,
                subject_token_type: None,
                scope: None,
                provider: None,
                resource: Vec::new(),
                allowed_service_ids: Vec::new(),
                allow_all_services: None,
                allowed_node_ids: Vec::new(),
                allow_all_nodes: None,
            },
        )
        .await
        .expect_err("should reject missing refresh_token");
        assert!(matches!(err, AppError::BadRequest(msg) if msg.contains("refresh_token")));
    }

    fn refresh_grant_request(refresh_token: &str) -> TokenRequest {
        TokenRequest {
            grant_type: "refresh_token".to_string(),
            code: None,
            redirect_uri: None,
            client_id: None,
            client_secret: None,
            code_verifier: None,
            refresh_token: Some(refresh_token.to_string().into()),
            subject_token: None,
            subject_token_type: None,
            scope: None,
            provider: None,
            resource: Vec::new(),
            allowed_service_ids: Vec::new(),
            allow_all_services: None,
            allowed_node_ids: Vec::new(),
            allow_all_nodes: None,
        }
    }

    async fn refresh_grant_error(
        state: &AppState,
        refresh_token: &str,
        client_id: &str,
    ) -> (StatusCode, String) {
        let mut request = refresh_grant_request(refresh_token);
        request.client_id = Some(client_id.into());
        let response = token(
            AuditIp(None),
            State(state.clone()),
            None,
            TelemetryContext::default(),
            HeaderMap::new(),
            Form(request),
        )
        .await;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .expect("read token error body");
        let body: serde_json::Value =
            serde_json::from_slice(&body).expect("token error body is JSON");
        (
            status,
            body["error"].as_str().unwrap_or_default().to_string(),
        )
    }

    fn stored_refresh_token(jti: &str, client_id: &str, user_id: &str) -> RefreshToken {
        let now = Utc::now();
        RefreshToken {
            protected_consent: None,
            id: Uuid::new_v4().to_string(),
            jti: jti.to_string(),
            client_id: client_id.to_string(),
            user_id: user_id.to_string(),
            session_id: None,
            scope: Some("openid proxy".to_string()),
            expires_at: now + Duration::days(7),
            revoked: false,
            replaced_by: None,
            revoked_at: None,
            resource_uris: Vec::new(),
            allowed_service_ids: Vec::new(),
            allow_all_services: true,
            created_at: now,
        }
    }

    #[tokio::test]
    async fn refresh_grant_reports_dead_refresh_tokens_as_invalid_grant() {
        let Some(db) = connect_test_database("oauth_refresh_invalid_grant").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let user = Uuid::new_v4();
        let client_id = Uuid::new_v4().to_string();
        // Active, so these cases reach the revocation checks rather than the
        // deactivated-client check covered by the next test.
        insert_public_client(&db, &client_id, "openid proxy").await;
        let refresh_tokens = db.collection::<RefreshToken>(REFRESH_TOKENS);

        // Malformed.
        assert_eq!(
            refresh_grant_error(&state, "not-a-jwt", &client_id).await,
            (StatusCode::BAD_REQUEST, "invalid_grant".to_string())
        );

        // Expired (seven idle days).
        let mut expired_config = state.config.clone();
        expired_config.jwt_refresh_ttl_secs = -3600;
        let (expired, _) = jwt::generate_refresh_token(&state.jwt_keys, &expired_config, &user)
            .expect("mint expired refresh token");
        assert_eq!(
            refresh_grant_error(&state, &expired, &client_id).await,
            (StatusCode::BAD_REQUEST, "invalid_grant".to_string())
        );

        // Signed but unknown (row gone).
        let (unknown, _) = jwt::generate_refresh_token(&state.jwt_keys, &state.config, &user)
            .expect("mint refresh token");
        assert_eq!(
            refresh_grant_error(&state, &unknown, &client_id).await,
            (StatusCode::BAD_REQUEST, "invalid_grant".to_string())
        );

        // Revoked without rotation.
        let (revoked, revoked_jti) =
            jwt::generate_refresh_token(&state.jwt_keys, &state.config, &user)
                .expect("mint refresh token");
        let mut row = stored_refresh_token(&revoked_jti, &client_id, &user.to_string());
        row.revoked = true;
        refresh_tokens
            .insert_one(&row)
            .await
            .expect("insert revoked");
        assert_eq!(
            refresh_grant_error(&state, &revoked, &client_id).await,
            (StatusCode::BAD_REQUEST, "invalid_grant".to_string())
        );

        // Rotated away more than the reuse grace period ago.
        let (stale, stale_jti) = jwt::generate_refresh_token(&state.jwt_keys, &state.config, &user)
            .expect("mint refresh token");
        let mut row = stored_refresh_token(&stale_jti, &client_id, &user.to_string());
        row.revoked = true;
        row.revoked_at = Some(Utc::now() - Duration::hours(1));
        row.replaced_by = Some(Uuid::new_v4().to_string());
        refresh_tokens
            .insert_one(&row)
            .await
            .expect("insert rotated");
        assert_eq!(
            refresh_grant_error(&state, &stale, &client_id).await,
            (StatusCode::BAD_REQUEST, "invalid_grant".to_string())
        );

        // PD-3: a live legacy row without current consent must ask the client
        // to authorize again, while leaving the unconsumed record untouched.
        let (unbound, unbound_jti) =
            jwt::generate_refresh_token(&state.jwt_keys, &state.config, &user)
                .expect("mint legacy refresh token");
        let row = stored_refresh_token(&unbound_jti, &client_id, &user.to_string());
        refresh_tokens
            .insert_one(&row)
            .await
            .expect("insert legacy");
        assert_eq!(
            refresh_grant_error(&state, &unbound, &client_id).await,
            (StatusCode::BAD_REQUEST, "invalid_grant".to_string())
        );
        let unchanged = refresh_tokens
            .find_one(doc! {"_id": &row.id})
            .await
            .unwrap()
            .unwrap();
        assert!(!unchanged.revoked);
        assert!(unchanged.replaced_by.is_none());
        assert!(unchanged.protected_consent.is_none());
    }

    #[tokio::test]
    async fn confidential_refresh_requires_authentication_before_grant_validation() {
        let db = connect_test_database("oauth_refresh_client_auth")
            .await
            .unwrap();
        use crate::services::feature_flag_service as flags;
        flags::set_platform_override(
            &db,
            flags::OAUTH_REFRESH_CLIENT_AUTH_FLAG_KEY,
            &flags::FlagTarget::Global,
            true,
            "test",
        )
        .await
        .unwrap();
        let state = test_app_state(db.clone());
        let user = Uuid::new_v4();
        let client = "confidential";
        insert_public_client(&db, client, "openid").await;
        db.collection::<OauthClient>(OAUTH_CLIENTS).update_one(
            doc! {"_id": client},
            doc! {"$set":{"client_type":"confidential","client_secret_hash":crate::crypto::token::hash_token("test-secret")}},
        ).await.unwrap();
        let (refresh, jti) =
            jwt::generate_refresh_token(&state.jwt_keys, &state.config, &user).unwrap();
        let mut row = stored_refresh_token(&jti, client, &user.to_string());
        row.revoked = true;
        db.collection::<RefreshToken>(REFRESH_TOKENS)
            .insert_one(row)
            .await
            .unwrap();
        let tele = TelemetryContext::default();
        let headers = HeaderMap::new();
        for secret in [None, Some("different")] {
            let mut request = refresh_grant_request(&refresh);
            request.client_id = Some(client.into());
            request.client_secret = secret.map(|s| Zeroizing::new(s.to_owned()));
            assert!(matches!(
                Box::pin(token_inner(None, &state, &tele, &headers, request)).await,
                Err(AppError::AuthenticationFailed(_))
            ));
        }
        for basic in [false, true] {
            let mut request = refresh_grant_request(&refresh);
            let mut headers = HeaderMap::new();
            if basic {
                let value = base64::engine::general_purpose::STANDARD
                    .encode(format!("{client}:test-secret"));
                headers.insert(
                    header::AUTHORIZATION,
                    format!("Basic {value}").parse().unwrap(),
                );
            } else {
                request.client_id = Some(client.into());
                request.client_secret = Some("test-secret".to_owned().into());
            }
            assert!(matches!(
                Box::pin(token_inner(None, &state, &tele, &headers, request)).await,
                Err(AppError::ExternalTokenInvalid(_))
            ));
        }
    }

    #[tokio::test]
    async fn refresh_client_rollout_observes_legacy_requests_and_enforces_the_live_flag() {
        use crate::services::feature_flag_service as flags;
        use tracing::instrument::WithSubscriber;
        let db = connect_test_database("oauth_refresh_client_rollout")
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        let user = Uuid::new_v4().to_string();
        insert_person_user(&db, &user).await;
        let tele = TelemetryContext::default();
        for kind in ["public", "confidential"] {
            let client = format!("rollout-{kind}");
            insert_public_client(&db, &client, "openid").await;
            if kind == "confidential" {
                db.collection::<OauthClient>(OAUTH_CLIENTS).update_one(doc!{"_id": &client},
                    doc!{"$set":{"client_type":kind,"client_secret_hash":crate::crypto::token::hash_token("configured-secret")}}).await.unwrap();
            }
            let grant = consent_service::grant_consent(&db, &user, &client, "openid")
                .await
                .unwrap();
            let reference = consent_service::ensure_issuance_reference(&db, &grant)
                .await
                .unwrap();
            let issued = oauth_service::issue_oauth_refresh_token(
                &db,
                &state.config,
                &state.jwt_keys,
                &client,
                &user,
                "openid",
                &[],
                &[],
                true,
                Some(&reference),
            )
            .await
            .unwrap();
            let mut refresh = issued.refresh_token;
            let (file, subscriber) = oauth_service::observations::capture();
            async {
                for _ in 0..2 {
                    for reason in [
                        "missing_client_id",
                        "client_id_mismatch",
                        "ambiguous_credentials",
                        "invalid_basic",
                        "missing_client_secret",
                        "invalid_client_secret",
                    ] {
                        if kind == "public" && reason.ends_with("_secret") {
                            continue;
                        }
                        let mut headers = HeaderMap::new();
                        let mut request = refresh_grant_request(&refresh);
                        match reason {
                            "client_id_mismatch" => {
                                request.client_id = Some("untrusted-input".into())
                            }
                            "ambiguous_credentials" => {
                                request.client_secret = Some("private-form".to_owned().into());
                                headers
                                    .insert(header::AUTHORIZATION, "Basic YTpi".parse().unwrap());
                            }
                            "invalid_basic" => {
                                headers.insert(header::AUTHORIZATION, "Basic ?".parse().unwrap());
                            }
                            "missing_client_secret" => request.client_id = Some(client.clone()),
                            "invalid_client_secret" => {
                                request.client_id = Some(client.clone());
                                request.client_secret = Some("private-form".to_owned().into());
                            }
                            _ => {}
                        }
                        let tokens = Box::pin(token_inner(None, &state, &tele, &headers, request))
                            .await
                            .unwrap();
                        refresh = tokens.0.refresh_token.unwrap();
                    }
                }
            }
            .with_subscriber(subscriber)
            .await;
            let log = std::fs::read_to_string(file.path()).unwrap();
            let lines: Vec<_> = log
                .lines()
                .filter(|l| l.contains("oauth_refresh_client_auth_observation"))
                .collect();
            assert_eq!(lines.len(), if kind == "public" { 4 } else { 6 });
            for line in lines {
                assert!(line.contains(&client) && line.contains(kind) && line.contains("count=1"));
                for private in ["untrusted-input", "private-form", "YTpi", &user, &refresh] {
                    assert!(!line.contains(private));
                }
            }
            flags::set_platform_override(
                &db,
                flags::OAUTH_REFRESH_CLIENT_AUTH_FLAG_KEY,
                &flags::FlagTarget::Global,
                true,
                "test",
            )
            .await
            .unwrap();
            let headers = HeaderMap::new();
            let missing = Box::pin(token_inner(
                None,
                &state,
                &tele,
                &headers,
                refresh_grant_request(&refresh),
            ))
            .await;
            assert!(matches!(missing, Err(AppError::AuthenticationFailed(_))));
            let mut wrong = refresh_grant_request(&refresh);
            wrong.client_id = Some("untrusted-input".into());
            assert!(matches!(
                Box::pin(token_inner(None, &state, &tele, &headers, wrong)).await,
                Err(AppError::ExternalTokenInvalid(_))
            ));
            let mut valid = refresh_grant_request(&refresh);
            valid.client_id = Some(client.clone());
            if kind == "confidential" {
                valid.client_secret = Some("configured-secret".to_owned().into());
            }
            let renewed = Box::pin(token_inner(None, &state, &tele, &headers, valid))
                .await
                .unwrap();
            assert!(renewed.0.refresh_token.is_some());
            flags::set_platform_override(
                &db,
                flags::OAUTH_REFRESH_CLIENT_AUTH_FLAG_KEY,
                &flags::FlagTarget::Global,
                false,
                "test",
            )
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn concurrent_public_refreshes_return_the_same_successor() {
        let db = connect_test_database("oauth_parallel_refresh")
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        let user = Uuid::new_v4().to_string();
        let client = "parallel-client";
        insert_person_user(&db, &user).await;
        insert_public_client(&db, client, "openid").await;
        let consent =
            consent_service::grant_consent_with_services(&db, &user, client, "openid", None)
                .await
                .unwrap();
        let reference = consent_service::ensure_issuance_reference(&db, &consent)
            .await
            .unwrap();
        let issued = oauth_service::issue_oauth_refresh_token(
            &db,
            &state.config,
            &state.jwt_keys,
            client,
            &user,
            "openid",
            &[],
            &[],
            true,
            Some(&reference),
        )
        .await
        .unwrap();
        let headers = HeaderMap::new();
        let tele = TelemetryContext::default();
        let renew = || {
            let mut request = refresh_grant_request(&issued.refresh_token);
            request.client_id = Some(client.into());
            token_inner(None, &state, &tele, &headers, request)
        };
        let (first, second) = tokio::join!(Box::pin(renew()), Box::pin(renew()));
        // Each answer signs the token itself, so only its ID has to be the same.
        let token_id = |answer: AppResult<Json<TokenResponse>>| {
            let token = answer.unwrap().0.refresh_token.unwrap();
            jwt::verify_token(&state.jwt_keys, &state.config, &token)
                .unwrap()
                .jti
        };
        assert_eq!(token_id(first), token_id(second));
        let rows = db.collection::<RefreshToken>(REFRESH_TOKENS);
        assert_eq!(
            rows.count_documents(doc! {"client_id":client,"revoked":false})
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn oauth_refresh_after_grace_retires_only_its_successors() {
        let db = connect_test_database("oauth_refresh_family").await.unwrap();
        use crate::services::feature_flag_service as flags;
        flags::set_platform_override(
            &db,
            flags::OAUTH_REFRESH_CLIENT_AUTH_FLAG_KEY,
            &flags::FlagTarget::Global,
            true,
            "test",
        )
        .await
        .unwrap();
        let state = test_app_state(db.clone());
        let user = Uuid::new_v4();
        let client = "family-client";
        insert_public_client(&db, client, "openid").await;
        let rows = db.collection::<RefreshToken>(REFRESH_TOKENS);
        let (refresh, jti) =
            jwt::generate_refresh_token(&state.jwt_keys, &state.config, &user).unwrap();
        let mut parent = stored_refresh_token(&jti, client, &user.to_string());
        let child = stored_refresh_token("child", client, &user.to_string());
        let sibling = stored_refresh_token("independent", client, &user.to_string());
        parent.revoked = true;
        parent.replaced_by = Some(child.id.clone());
        parent.revoked_at = Some(Utc::now() - Duration::minutes(3));
        rows.insert_many([&parent, &child, &sibling]).await.unwrap();
        let tele = TelemetryContext::default();
        let headers = HeaderMap::new();
        for (supplied_id, expected_error) in [
            (None, "invalid_client"),
            (Some("independent-client"), "invalid_grant"),
        ] {
            let mut request = refresh_grant_request(&refresh);
            request.client_id = supplied_id.map(str::to_owned);
            let outcome = Box::pin(token_inner(None, &state, &tele, &headers, request)).await;
            assert!(
                matches!(outcome, Err(ref error) if error.oauth_error_code() == expected_error)
            );
            assert!(
                !rows
                    .find_one(doc! {"_id": &child.id})
                    .await
                    .unwrap()
                    .unwrap()
                    .revoked
            );
        }
        flags::set_platform_override(
            &db,
            flags::OAUTH_REFRESH_CLIENT_AUTH_FLAG_KEY,
            &flags::FlagTarget::Global,
            false,
            "test",
        )
        .await
        .unwrap();
        let mut request = refresh_grant_request(&refresh);
        request.client_id = Some(client.into());
        assert!(matches!(
            Box::pin(token_inner(None, &state, &tele, &headers, request)).await,
            Err(AppError::ExternalTokenInvalid(_))
        ));
        assert!(
            rows.find_one(doc! {"_id": child.id})
                .await
                .unwrap()
                .unwrap()
                .revoked
        );
        assert!(
            !rows
                .find_one(doc! {"_id": sibling.id})
                .await
                .unwrap()
                .unwrap()
                .revoked
        );
    }

    #[tokio::test]
    async fn refresh_grant_reports_deactivated_client_as_invalid_client() {
        let Some(db) = connect_test_database("oauth_refresh_inactive_client").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let user = Uuid::new_v4();
        let (refresh, jti) = jwt::generate_refresh_token(&state.jwt_keys, &state.config, &user)
            .expect("mint refresh token");
        let client_id = Uuid::new_v4().to_string();
        // No active `oauth_clients` row exists for this client id.
        db.collection::<RefreshToken>(REFRESH_TOKENS)
            .insert_one(stored_refresh_token(&jti, &client_id, &user.to_string()))
            .await
            .expect("insert refresh token");

        assert_eq!(
            refresh_grant_error(&state, &refresh, &client_id).await,
            (StatusCode::UNAUTHORIZED, "invalid_client".to_string())
        );
    }

    #[tokio::test]
    async fn token_inner_rejects_unsupported_grant_type() {
        let Some(db) = connect_test_database("oauth_ext_bad_grant").await else {
            return;
        };
        let state = test_app_state(db);
        let err = token_inner(
            None,
            &state,
            &TelemetryContext::default(),
            &HeaderMap::new(),
            TokenRequest {
                grant_type: "magic_grant".to_string(),
                code: None,
                redirect_uri: None,
                client_id: None,
                client_secret: None,
                code_verifier: None,
                refresh_token: None,
                subject_token: None,
                subject_token_type: None,
                scope: None,
                provider: None,
                resource: Vec::new(),
                allowed_service_ids: Vec::new(),
                allow_all_services: None,
                allowed_node_ids: Vec::new(),
                allow_all_nodes: None,
            },
        )
        .await
        .expect_err("should reject unsupported grant_type");
        assert!(matches!(err, AppError::UnsupportedGrantType(_)));
    }

    #[tokio::test]
    async fn authorize_decision_rejects_resource_selection_outside_signed_request() {
        let Some(db) = connect_test_database("oauth_consent_resource_tamper").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let client_id = "oauth-consent-resource-tamper-client";
        let requested_resource = "http://localhost:3001/api/v1/proxy/s/openai".to_string();
        let tampered_resource = "http://localhost:3001/api/v1/proxy/s/anthropic".to_string();
        let now = Utc::now();

        insert_person_user(&db, &user_id).await;
        db.collection::<OauthClient>(OAUTH_CLIENTS)
            .insert_one(OauthClient {
                token_issuer: None,
                id: client_id.to_string(),
                client_name: "Resource Tamper Test".to_string(),
                client_secret_hash: String::new(),
                redirect_uris: vec!["http://localhost/callback".to_string()],
                allowed_scopes: "openid".to_string(),
                scope_provenance: Default::default(),
                grant_types: "authorization_code refresh_token".to_string(),
                client_type: "public".to_string(),
                is_active: true,
                delegation_scopes: String::new(),
                default_service_catalog_slugs: Vec::new(),
                broker_capability_enabled: false,
                first_party_management: false,
                organization_directory_enabled: false,
                client_key_renewal_enabled: false,
                identity_event_url: None,
                identity_event_secret_encrypted: None,
                identity_event_generation: None,
                org_ids: Vec::new(),
                revocation_webhook_url: None,
                revocation_webhook_secret_encrypted: None,
                connection_webhook_url: None,
                connection_webhook_secret_encrypted: None,
                connection_webhook_key_id: None,
                secret_context_versions: Default::default(),
                connection_webhook_enabled: false,
                created_by: None,
                created_at: now,
                updated_at: now,
            })
            .await
            .expect("insert oauth client");

        let trusted_params = AuthorizeQuery {
            service_access_mode: None,
            include_granted_scopes: false,
            requested_service_ids: Vec::new(),
            incremental_consent: None,
            machine_approval_request_id: None,
            consent_request_iat: None,
            consent_request_fence: None,
            response_type: "code".to_string(),
            client_id: client_id.to_string(),
            redirect_uri: "http://localhost/callback".to_string(),
            scope: Some("openid".to_string()),
            state: Some("state-1".to_string()),
            code_challenge: Some("challenge".to_string()),
            code_challenge_method: Some("S256".to_string()),
            nonce: None,
            external_subject_platform: None,
            external_subject_tenant: None,
            external_subject_external_user_id: None,
            binding_grant_id: None,
            prompt: None,
            request_uri: None,
            resource: vec![requested_resource],
        };
        let consent_request =
            sign_consent_request(&state, &user_id, &trusted_params, "openid").unwrap();

        let err = match authorize_decision(
            State(state),
            OptionalAuthUser(Some(crate::test_utils::test_auth_user(&user_id))),
            TelemetryContext::default(),
            Form(ConsentDecisionForm {
                write_access: None,
                service_access_mode: None,
                requested_service_ids: Vec::new(),
                response_type: "code".to_string(),
                client_id: client_id.to_string(),
                redirect_uri: "http://localhost/callback".to_string(),
                scope: Some("openid".to_string()),
                state: Some("state-1".to_string()),
                code_challenge: Some("challenge".to_string()),
                code_challenge_method: Some("S256".to_string()),
                nonce: None,
                external_subject_platform: None,
                external_subject_tenant: None,
                external_subject_external_user_id: None,
                binding_grant_id: None,
                prompt: None,
                allow_all_services: true,
                allowed_service_ids: Vec::new(),
                consent_request: Some(consent_request),
                resource: vec![tampered_resource],
                decision: "allow".to_string(),
                browser_form: false,
            }),
        )
        .await
        {
            Ok(_) => panic!("tampered resource selection must be rejected"),
            Err(err) => err,
        };

        assert!(
            matches!(err, AppError::InvalidTarget(msg) if msg.contains("original authorization request"))
        );
    }

    #[tokio::test]
    async fn token_inner_client_credentials_rejects_missing_client_id() {
        let Some(db) = connect_test_database("oauth_ext_cc_no_id").await else {
            return;
        };
        let state = test_app_state(db);
        let err = token_inner(
            None,
            &state,
            &TelemetryContext::default(),
            &HeaderMap::new(),
            TokenRequest {
                grant_type: "client_credentials".to_string(),
                code: None,
                redirect_uri: None,
                client_id: None,
                client_secret: Some("some-secret".to_string().into()),
                code_verifier: None,
                refresh_token: None,
                subject_token: None,
                subject_token_type: None,
                scope: None,
                provider: None,
                resource: Vec::new(),
                allowed_service_ids: Vec::new(),
                allow_all_services: None,
                allowed_node_ids: Vec::new(),
                allow_all_nodes: None,
            },
        )
        .await
        .expect_err("should reject missing client_id");
        assert!(matches!(err, AppError::BadRequest(msg) if msg.contains("client_id")));
    }

    #[tokio::test]
    async fn token_inner_client_credentials_rejects_missing_secret() {
        let Some(db) = connect_test_database("oauth_ext_cc_no_secret").await else {
            return;
        };
        let state = test_app_state(db);
        let err = token_inner(
            None,
            &state,
            &TelemetryContext::default(),
            &HeaderMap::new(),
            TokenRequest {
                grant_type: "client_credentials".to_string(),
                code: None,
                redirect_uri: None,
                client_id: Some("some-client".to_string()),
                client_secret: None,
                code_verifier: None,
                refresh_token: None,
                subject_token: None,
                subject_token_type: None,
                scope: None,
                provider: None,
                resource: Vec::new(),
                allowed_service_ids: Vec::new(),
                allow_all_services: None,
                allowed_node_ids: Vec::new(),
                allow_all_nodes: None,
            },
        )
        .await
        .expect_err("should reject missing client_secret");
        assert!(matches!(err, AppError::BadRequest(msg) if msg.contains("client_secret")));
    }

    #[tokio::test]
    async fn token_exchange_rejects_missing_subject_token() {
        let Some(db) = connect_test_database("oauth_ext_te_no_subject").await else {
            return;
        };
        let state = test_app_state(db);
        let err = token_inner(
            None,
            &state,
            &TelemetryContext::default(),
            &HeaderMap::new(),
            TokenRequest {
                grant_type: "urn:ietf:params:oauth:grant-type:token-exchange".to_string(),
                code: None,
                redirect_uri: None,
                client_id: Some("some-client".to_string()),
                client_secret: None,
                code_verifier: None,
                refresh_token: None,
                subject_token: None,
                subject_token_type: Some(
                    "urn:ietf:params:oauth:token-type:access_token".to_string(),
                ),
                scope: None,
                provider: None,
                resource: Vec::new(),
                allowed_service_ids: Vec::new(),
                allow_all_services: None,
                allowed_node_ids: Vec::new(),
                allow_all_nodes: None,
            },
        )
        .await
        .expect_err("should reject missing subject_token");
        assert!(matches!(err, AppError::BadRequest(msg) if msg.contains("subject_token")));
    }

    #[tokio::test]
    async fn token_exchange_rejects_unsupported_subject_token_type() {
        let Some(db) = connect_test_database("oauth_ext_te_bad_type").await else {
            return;
        };
        let state = test_app_state(db);
        let err = token_inner(
            None,
            &state,
            &TelemetryContext::default(),
            &HeaderMap::new(),
            TokenRequest {
                grant_type: "urn:ietf:params:oauth:grant-type:token-exchange".to_string(),
                code: None,
                redirect_uri: None,
                client_id: Some("some-client".to_string()),
                client_secret: None,
                code_verifier: None,
                refresh_token: None,
                subject_token: Some("some-token".to_string().into()),
                subject_token_type: Some("urn:unknown:type".to_string()),
                scope: None,
                provider: None,
                resource: Vec::new(),
                allowed_service_ids: Vec::new(),
                allow_all_services: None,
                allowed_node_ids: Vec::new(),
                allow_all_nodes: None,
            },
        )
        .await
        .expect_err("should reject unsupported subject_token_type");
        assert!(
            matches!(err, AppError::BadRequest(msg) if msg.contains("Unsupported subject_token_type"))
        );
    }

    #[test]
    fn needs_success_page_returns_true_for_loopback() {
        assert!(needs_success_page("http://127.0.0.1/callback"));
        assert!(needs_success_page("http://localhost/callback"));
        assert!(needs_success_page("http://[::1]/callback"));
    }

    #[test]
    fn needs_success_page_returns_true_for_custom_scheme() {
        assert!(needs_success_page("cursor://callback"));
        assert!(needs_success_page("vscode://callback"));
    }

    #[test]
    fn needs_success_page_returns_false_for_remote_url() {
        assert!(!needs_success_page("https://app.example.com/callback"));
    }

    #[tokio::test]
    async fn success_page_is_script_free_and_escapes_native_callback() {
        let response = oauth_success_page("cursor://callback?state=\"&code=fixture");
        let csp = response
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|value| value.to_str().ok())
            .expect("success page CSP header")
            .to_owned();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .expect("read success page");
        let html = String::from_utf8(body.to_vec()).expect("UTF-8 success page");
        assert!(!html.contains("<script"));
        assert!(html.contains("state=&quot;"));
        assert!(csp.contains("default-src 'none'"));
        assert!(csp.contains("style-src 'unsafe-inline'"));
        assert!(!csp.contains("script-src"));
    }

    #[test]
    fn accepts_json_returns_true_for_json_accept() {
        let mut headers = HeaderMap::new();
        headers.insert("accept", "application/json".parse().unwrap());
        assert!(accepts_json(&headers));
    }

    #[test]
    fn accepts_json_returns_false_for_html_accept() {
        let mut headers = HeaderMap::new();
        headers.insert("accept", "text/html".parse().unwrap());
        assert!(!accepts_json(&headers));
    }

    #[test]
    fn parse_prompt_empty_returns_empty_set() {
        assert!(parse_prompt(None).is_empty());
        assert!(parse_prompt(Some("")).is_empty());
    }

    #[test]
    fn parse_prompt_splits_space_separated_values() {
        let prompts = parse_prompt(Some("login consent"));
        assert!(prompts.contains("login"));
        assert!(prompts.contains("consent"));
        assert_eq!(prompts.len(), 2);
    }

    #[test]
    fn intersect_service_ids_preserves_requested_order_and_dedupes() {
        let requested = vec![
            "svc-2".to_string(),
            "svc-1".to_string(),
            "svc-2".to_string(),
            "svc-3".to_string(),
        ];
        let consented = vec!["svc-1".to_string(), "svc-2".to_string()];

        assert_eq!(
            intersect_service_ids(&requested, &consented),
            vec!["svc-2".to_string(), "svc-1".to_string()]
        );
    }

    #[test]
    fn intersect_service_ids_empty_when_disjoint() {
        let requested = vec!["svc-3".to_string()];
        let consented = vec!["svc-1".to_string(), "svc-2".to_string()];

        assert!(intersect_service_ids(&requested, &consented).is_empty());
    }

    #[tokio::test]
    async fn external_subject_binding_listing_requires_confidential_authority() {
        let db =
            crate::test_utils::connect_transaction_test_database("public_binding_list_refused")
                .await;
        let state = test_app_state(db.clone());
        insert_public_client(&db, "public-list", "openid").await;
        let Json(response) = list_bindings_by_external_subject(
            State(state),
            HeaderMap::new(),
            Query(ListBindingsByExternalSubjectQuery {
                client_id: Some("public-list".into()),
                client_secret: Some(Zeroizing::new("ignored-public-secret".to_owned())),
                external_subject_platform: Some("lark".into()),
                external_subject_tenant: None,
                external_subject_external_user_id: Some("secret-subject".into()),
            }),
        )
        .await
        .unwrap();
        assert!(response.bindings.is_empty());
        db.drop().await.unwrap();
    }

    async fn revocation_sa(state: &AppState, name: &str) -> (ServiceAccount, String, String) {
        let owner = Uuid::new_v4().to_string();
        let (sa, secret) = service_account_service::create_service_account(
            &state.db,
            name,
            None,
            "proxy:*",
            &[],
            None,
            &owner,
        )
        .await
        .unwrap();
        let token = service_account_service::authenticate_client_credentials(
            &state.db,
            &state.config,
            &state.jwt_keys,
            &sa.client_id,
            &secret,
            None,
        )
        .await
        .unwrap();
        (sa, secret, token.access_token)
    }
    async fn sa_middleware_accepts(state: &AppState, raw: &str) -> bool {
        use axum::extract::FromRequestParts;
        let request = axum::http::Request::builder()
            .uri("/api/v1/proxy/example/test")
            .header("Authorization", format!("Bearer {raw}"))
            .body(())
            .unwrap();
        let (mut parts, _) = request.into_parts();
        crate::mw::auth::AuthUser::from_request_parts(&mut parts, state)
            .await
            .is_ok()
    }
    #[tokio::test]
    async fn service_account_can_revoke_its_own_token_without_issuing_a_replacement() {
        let db = crate::test_utils::connect_transaction_test_database("oauth_sa_self_revoke").await;
        let state = test_app_state(db.clone());
        let (sa, secret, raw) = revocation_sa(&state, "self").await;
        assert!(sa_middleware_accepts(&state, &raw).await);
        let body: RevokeRequest = serde_json::from_value(
            serde_json::json!({"token":raw,"client_id":sa.client_id,"client_secret":secret}),
        )
        .unwrap();
        assert_eq!(
            revoke(
                AuditIp(None),
                State(state.clone()),
                HeaderMap::new(),
                Form(body)
            )
            .await
            .unwrap(),
            StatusCode::OK
        );
        assert!(!sa_middleware_accepts(&state, &raw).await);
        assert_eq!(
            db.collection::<mongodb::bson::Document>(
                crate::models::service_account_token::COLLECTION_NAME
            )
            .count_documents(doc! {})
            .await
            .unwrap(),
            1
        );
        db.drop().await.unwrap();
    }
    #[tokio::test]
    async fn service_account_and_oauth_clients_cannot_revoke_another_accounts_token() {
        let db =
            crate::test_utils::connect_transaction_test_database("oauth_sa_foreign_revoke").await;
        let state = test_app_state(db.clone());
        let (owner, secret, raw) = revocation_sa(&state, "owner").await;
        let (other, other_secret, _) = revocation_sa(&state, "other").await;
        insert_public_client(&db, "ordinary-client", "openid").await;
        for (client, credential) in [
            (other.client_id.as_str(), other_secret.as_str()),
            ("ordinary-client", ""),
            (owner.client_id.as_str(), "incorrect-secret"),
        ] {
            let body: RevokeRequest = serde_json::from_value(
                serde_json::json!({"token":raw,"client_id":client,"client_secret":credential}),
            )
            .unwrap();
            assert_eq!(
                revoke(
                    AuditIp(None),
                    State(state.clone()),
                    HeaderMap::new(),
                    Form(body)
                )
                .await
                .unwrap(),
                StatusCode::OK
            );
            assert!(sa_middleware_accepts(&state, &raw).await);
        }
        let body: RevokeRequest = serde_json::from_value(
            serde_json::json!({"token":raw,"client_id":owner.client_id,"client_secret":secret}),
        )
        .unwrap();
        revoke(
            AuditIp(None),
            State(state.clone()),
            HeaderMap::new(),
            Form(body),
        )
        .await
        .unwrap();
        assert!(!sa_middleware_accepts(&state, &raw).await);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn revoke_refresh_is_bound_to_authenticated_client() {
        let db =
            crate::test_utils::connect_transaction_test_database("revoke_refresh_client_binding")
                .await;
        let state = test_app_state(db.clone());
        for client in ["client-a", "client-b"] {
            insert_public_client(&db, client, "openid").await;
        }
        let user = Uuid::new_v4();
        let (raw, jti) =
            jwt::generate_refresh_token(&state.jwt_keys, &state.config, &user).unwrap();
        db.collection::<RefreshToken>(REFRESH_TOKENS)
            .insert_one(stored_refresh_token(&jti, "client-a", &user.to_string()))
            .await
            .unwrap();
        for (client, revoked) in [("client-b", false), ("client-a", true)] {
            let body: RevokeRequest =
                serde_json::from_value(serde_json::json!({"token":raw,"client_id":client}))
                    .unwrap();
            assert_eq!(
                revoke(
                    AuditIp(None),
                    State(state.clone()),
                    HeaderMap::new(),
                    Form(body)
                )
                .await
                .unwrap(),
                StatusCode::OK
            );
            let row = db
                .collection::<RefreshToken>(REFRESH_TOKENS)
                .find_one(doc! {"jti":&jti})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.revoked, revoked);
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn get_binding_accepts_public_client_id_without_secret() {
        let Some(db) = connect_test_database("oauth_broker_public_get").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let client_id = "public-broker-get";
        let other_client_id = "public-broker-get-other";
        let raw_binding_id = crate::models::oauth_broker_binding::generate_binding_id();
        let user_id = Uuid::new_v4().to_string();
        insert_public_client(
            &db,
            client_id,
            &format!("openid profile {BROKER_BINDING_SCOPE}"),
        )
        .await;
        insert_public_client(
            &db,
            other_client_id,
            &format!("openid profile {BROKER_BINDING_SCOPE}"),
        )
        .await;
        insert_binding_for_client(
            &state,
            client_id,
            &raw_binding_id,
            &user_id,
            vec!["openid".to_string()],
        )
        .await;

        let Json(response) = get_binding(
            State(state.clone()),
            HeaderMap::new(),
            Path(raw_binding_id.clone()),
            Query(GetBindingQuery {
                client_id: Some(client_id.to_string()),
                client_secret: None,
            }),
        )
        .await
        .expect("get binding");
        assert_eq!(response.client_id, client_id);
        assert_eq!(response.nyx_subject, user_id);

        let wrong_owner = get_binding(
            State(state),
            HeaderMap::new(),
            Path(raw_binding_id),
            Query(GetBindingQuery {
                client_id: Some(other_client_id.to_string()),
                client_secret: None,
            }),
        )
        .await;
        assert!(matches!(wrong_owner, Err(AppError::NotFound(_))));
    }

    async fn default_service_request(db: &mongodb::Database, org_id: &str) -> AuthorizeQuery {
        use crate::models::downstream_service::{
            COLLECTION_NAME, DownstreamService, PlatformKeyAudience, PlatformKeyConfig,
            test_helpers::dummy_service,
        };

        let mut public = dummy_service();
        public.id = Uuid::new_v4().to_string();
        public.name = "Chrono LLM (public)".into();
        public.slug = "chrono-llm-public".into();
        public.auth_method = "bearer".into();
        public.credential_encrypted = Uuid::new_v4().as_bytes().to_vec();
        public.platform_key = Some(PlatformKeyConfig {
            enabled: true,
            audience: PlatformKeyAudience::Public,
            ..Default::default()
        });
        let mut restricted = public.clone();
        restricted.id = Uuid::new_v4().to_string();
        restricted.slug = "org-only".into();
        restricted.name = "Org only".into();
        restricted.platform_key = Some(PlatformKeyConfig {
            enabled: true,
            audience: PlatformKeyAudience::Restricted,
            allowed_owner_ids: vec![org_id.to_string()],
            ..Default::default()
        });
        db.collection::<DownstreamService>(COLLECTION_NAME)
            .insert_many([&public, &restricted])
            .await
            .unwrap();

        let client_id = "default-services";
        insert_public_client(db, client_id, "openid proxy").await;
        db.collection::<OauthClient>(OAUTH_CLIENTS)
            .update_one(
                doc! { "_id": client_id },
                doc! { "$set": { "default_service_catalog_slugs": [public.slug, restricted.slug] } },
            )
            .await
            .unwrap();
        serde_json::from_value(serde_json::json!({
            "response_type": "code", "client_id": client_id, "scope": "openid proxy",
            "redirect_uri": "https://app.example/callback",
            "code_challenge": "challenge", "code_challenge_method": "S256"
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn authorize_defaults_preselect_personal_service_without_provisioning_org() {
        let Some(db) = connect_test_database("oauth_default_review").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let org_id = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&org_id, UserType::Org))
            .await
            .unwrap();
        let params = default_service_request(&db, &org_id).await;
        for browser in [true, false] {
            let user_id = Uuid::new_v4().to_string();
            insert_person_user(&db, &user_id).await;
            db.collection::<crate::models::org_membership::OrgMembership>(ORG_MEMBERSHIPS)
                .insert_one(test_membership(&org_id, &user_id, OrgRole::Member, None))
                .await
                .unwrap();
            let auth = crate::test_utils::test_auth_user(&user_id);
            let result = authorize_inner(
                &state,
                OptionalAuthUser(Some(auth.clone())),
                &params,
                browser,
                None,
            )
            .await;
            let url = match result {
                Ok(response) if browser => response.headers()[axum::http::header::LOCATION]
                    .to_str()
                    .unwrap()
                    .to_owned(),
                Err(AppError::ConsentRequired { consent_url }) if !browser => consent_url,
                _ => panic!("expected consent review"),
            };
            let url = url::Url::parse(&url).unwrap();
            let values = |key: &str| {
                url.query_pairs()
                    .filter(|(name, _)| name == key)
                    .map(|(_, value)| value.into_owned())
                    .collect::<Vec<_>>()
            };
            let Json(inventory) = crate::handlers::user_services_handler::list_user_services(
                State(state.clone()),
                auth,
            )
            .await
            .unwrap();
            assert_eq!(inventory.services.len(), 1);
            let service = &inventory.services[0];
            assert_eq!(
                service.catalog_service_name.as_deref(),
                Some("Chrono LLM (public)")
            );
            assert!(service.is_active);
            assert_eq!(values("preselect_service_ids"), [service.id.as_str()]);
            assert_eq!(values("unmatched_defaults"), ["Org only"]);
            assert_eq!(
                db.collection::<UserService>(USER_SERVICES)
                    .count_documents(doc! { "user_id": &org_id })
                    .await
                    .unwrap(),
                0
            );
        }
    }

    #[tokio::test]
    async fn authorize_defaults_skip_silent_probes_and_non_session_callers() {
        let Some(db) = connect_test_database("oauth_default_skip").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        insert_person_user(&db, &user_id).await;
        let mut params = default_service_request(&db, &Uuid::new_v4().to_string()).await;
        let mut auth = crate::test_utils::test_auth_user(&user_id);
        params.prompt = Some("none".into());
        for browser in [true, false] {
            let result = authorize_inner(
                &state,
                OptionalAuthUser(Some(auth.clone())),
                &params,
                browser,
                None,
            )
            .await;
            if browser {
                assert!(
                    result.unwrap().headers()[axum::http::header::LOCATION]
                        .to_str()
                        .unwrap()
                        .contains("error=consent_required")
                );
            } else {
                assert!(matches!(result, Err(AppError::ConsentRequired { .. })));
            }
        }
        params.prompt = None;
        for method in [
            AuthMethod::ApiKey,
            AuthMethod::Delegated,
            AuthMethod::AccessToken,
        ] {
            let first_party = method == AuthMethod::AccessToken;
            auth.auth_method = method;
            let result = authorize_inner(
                &state,
                OptionalAuthUser(Some(auth.clone())),
                &params,
                true,
                None,
            )
            .await;
            assert_eq!(result.is_ok(), first_party);
        }
        assert_eq!(
            db.collection::<UserService>(USER_SERVICES)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn authorize_defaults_fall_back_to_matching_when_provider_lookup_fails() {
        let Some(db) = connect_test_database("oauth_default_fallback").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        insert_person_user(&db, &user_id).await;
        let auth = crate::test_utils::test_auth_user(&user_id);
        let mut params = default_service_request(&db, &Uuid::new_v4().to_string()).await;

        insert_public_client(&db, "no-defaults", "openid proxy").await;
        let client_id = std::mem::replace(&mut params.client_id, "no-defaults".into());
        authorize_inner(
            &state,
            OptionalAuthUser(Some(auth.clone())),
            &params,
            true,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            db.collection::<UserService>(USER_SERVICES)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );

        params.client_id = client_id;
        db.collection::<mongodb::bson::Document>(crate::models::provider_config::COLLECTION_NAME)
            .insert_one(doc! { "_id": "incomplete-provider" })
            .await
            .unwrap();
        let response = authorize_inner(&state, OptionalAuthUser(Some(auth)), &params, true, None)
            .await
            .unwrap();
        let location = response.headers()[axum::http::header::LOCATION]
            .to_str()
            .unwrap();
        assert!(location.contains("unmatched_defaults=Chrono%20LLM%20%28public%29"));
        assert!(!location.contains("preselect_service_ids="));
    }

    #[tokio::test]
    async fn resolve_app_default_service_hints_matches_user_services_and_reports_unmatched() {
        let Some(db) = crate::test_utils::connect_test_database("oauth_default_hints").await else {
            return;
        };
        let state = crate::test_utils::test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let suffix = Uuid::new_v4().to_string();

        let mut matched_catalog = crate::models::downstream_service::test_helpers::dummy_service();
        matched_catalog.id = Uuid::new_v4().to_string();
        matched_catalog.slug = format!("hint-matched-{suffix}");
        matched_catalog.name = "Matched Service".to_string();
        let mut unmatched_catalog =
            crate::models::downstream_service::test_helpers::dummy_service();
        unmatched_catalog.id = Uuid::new_v4().to_string();
        unmatched_catalog.slug = format!("hint-unmatched-{suffix}");
        unmatched_catalog.name = "Unmatched Service".to_string();
        db.collection::<crate::models::downstream_service::DownstreamService>(
            crate::models::downstream_service::COLLECTION_NAME,
        )
        .insert_many(vec![&matched_catalog, &unmatched_catalog])
        .await
        .expect("insert catalog docs");

        let user_service_id = Uuid::new_v4().to_string();
        crate::services::service_history::collection::<UserService>(&db, USER_SERVICES)
            .insert_one(crate::test_utils::test_user_service(
                &user_service_id,
                &user_id,
                &format!("mine-{suffix}"),
                "endpoint-1",
                Some(&matched_catalog.id),
                None,
            ))
            .await
            .expect("insert user service");

        let mut client = OauthClient {
            token_issuer: None,
            id: Uuid::new_v4().to_string(),
            client_name: "Hint App".to_string(),
            client_secret_hash: "NONE".to_string(),
            redirect_uris: vec!["http://localhost/cb".to_string()],
            allowed_scopes: "openid".to_string(),
            scope_provenance: Default::default(),
            grant_types: "authorization_code".to_string(),
            client_type: "public".to_string(),
            is_active: true,
            delegation_scopes: String::new(),
            default_service_catalog_slugs: vec![
                matched_catalog.slug.clone(),
                unmatched_catalog.slug.clone(),
            ],
            broker_capability_enabled: false,
            first_party_management: false,
            organization_directory_enabled: false,
            client_key_renewal_enabled: false,
            identity_event_url: None,
            identity_event_secret_encrypted: None,
            identity_event_generation: None,
            org_ids: Vec::new(),
            revocation_webhook_url: None,
            revocation_webhook_secret_encrypted: None,
            connection_webhook_url: None,
            connection_webhook_secret_encrypted: None,
            connection_webhook_key_id: None,
            secret_context_versions: Default::default(),
            connection_webhook_enabled: false,
            created_by: Some("dev".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let hints = resolve_app_default_service_hints(&state, &client, &user_id)
            .await
            .expect("resolve hints");
        assert_eq!(hints.preselect_service_ids, vec![user_service_id.clone()]);
        assert_eq!(hints.unmatched_names, vec!["Unmatched Service".to_string()]);

        // Another user gets no matches -- both catalog names unmatched.
        let other = Uuid::new_v4().to_string();
        let other_hints = resolve_app_default_service_hints(&state, &client, &other)
            .await
            .expect("resolve hints for other user");
        assert!(other_hints.preselect_service_ids.is_empty());
        assert_eq!(other_hints.unmatched_names.len(), 2);

        // No declared defaults -> empty hints, no queries needed.
        client.default_service_catalog_slugs.clear();
        let empty = resolve_app_default_service_hints(&state, &client, &user_id)
            .await
            .expect("resolve empty hints");
        assert!(empty.preselect_service_ids.is_empty());
        assert!(empty.unmatched_names.is_empty());
    }

    #[test]
    fn build_consent_url_appends_default_service_hints_as_repeated_params() {
        let params = AuthorizeQuery {
            service_access_mode: None,
            include_granted_scopes: false,
            requested_service_ids: Vec::new(),
            incremental_consent: None,
            machine_approval_request_id: None,
            consent_request_iat: None,
            consent_request_fence: None,
            response_type: "code".to_string(),
            client_id: "c1".to_string(),
            redirect_uri: "http://localhost/cb".to_string(),
            scope: Some("openid".to_string()),
            state: None,
            code_challenge: None,
            code_challenge_method: None,
            nonce: None,
            external_subject_platform: None,
            external_subject_tenant: None,
            external_subject_external_user_id: None,
            binding_grant_id: None,
            prompt: None,
            request_uri: None,
            resource: vec![],
        };
        let hints = AppDefaultServiceHints {
            preselect_service_ids: vec!["svc-1".to_string(), "svc-2".to_string()],
            unmatched_names: vec!["Lark Bot".to_string()],
            ..AppDefaultServiceHints::default()
        };
        let url = build_consent_url(
            "https://app.example",
            &params,
            "Hint App",
            "openid",
            None,
            &hints,
        );
        assert!(url.contains("preselect_service_ids=svc-1"));
        assert!(url.contains("preselect_service_ids=svc-2"));
        assert!(url.contains("unmatched_defaults=Lark%20Bot"));

        let none = build_consent_url(
            "https://app.example",
            &params,
            "Hint App",
            "openid",
            None,
            &AppDefaultServiceHints::default(),
        );
        assert!(!none.contains("preselect_service_ids"));
        assert!(!none.contains("unmatched_defaults"));
    }

    #[test]
    fn frontend_authorization_error_url_carries_actionable_service_identity() {
        let url = build_frontend_authorization_error_url(
            "https://app.example/",
            &AppError::RequiredServiceNotConnected {
                service_slug: "chrono-llm-public".to_string(),
                service_name: "Chrono Public LLM".to_string(),
            },
        );
        let parsed = url::Url::parse(&url).expect("parse frontend error URL");
        let query = parsed
            .query_pairs()
            .into_owned()
            .collect::<std::collections::HashMap<_, _>>();

        assert_eq!(parsed.path(), "/error");
        assert_eq!(
            query.get("code").map(String::as_str),
            Some("required_service_not_connected")
        );
        assert_eq!(
            query.get("service_slug").map(String::as_str),
            Some("chrono-llm-public")
        );
        assert_eq!(
            query.get("service_name").map(String::as_str),
            Some("Chrono Public LLM")
        );
        assert_eq!(
            query.get("message").map(String::as_str),
            Some("Connect the required service, then retry authorization.")
        );
    }

    #[test]
    fn frontend_authorization_error_url_never_carries_error_details() {
        const SENTINEL: &str = "SENTINEL-db-host-10.0.0.7:27017";
        for err in [
            AppError::Internal(format!("mongo failure {SENTINEL}")),
            AppError::BadRequest(format!("bad client metadata {SENTINEL}")),
            AppError::Forbidden(format!("owner {SENTINEL} lacks access")),
        ] {
            let url = build_frontend_authorization_error_url("https://app.example/", &err);
            assert!(!url.contains("SENTINEL"), "{url}");
            let parsed = url::Url::parse(&url).expect("parse frontend error URL");
            let query = parsed
                .query_pairs()
                .into_owned()
                .collect::<std::collections::HashMap<_, _>>();
            assert_eq!(query.get("code").map(String::as_str), Some(err.error_key()));
            assert_eq!(
                query.get("message").map(String::as_str),
                Some(public_authorization_description(err.error_key()))
            );
        }
        let unknown = frontend_error_url("https://app.example", "internal_error");
        assert!(unknown.ends_with(
            "message=Authorization%20could%20not%20be%20completed.%20Restart%20authorization."
        ));
    }

    #[tokio::test]
    async fn malformed_authorize_query_detail_stays_out_of_public_responses() {
        use axum::extract::FromRequestParts as _;
        const SENTINEL: &str = "SENTINELvariant";
        let (mut parts, ()) = axum::http::Request::builder()
            .uri(format!(
                "/api/v1/oauth/authorize?client_id=c&service_access_mode={SENTINEL}"
            ))
            .body(())
            .unwrap()
            .into_parts();
        let Err(rejection) =
            axum_extra::extract::Query::<AuthorizeQuery>::from_request_parts(&mut parts, &()).await
        else {
            panic!("an unknown service_access_mode must be rejected");
        };
        // The real rejection echoes the submitted value; responses must not.
        assert!(
            rejection.body_text().contains(SENTINEL),
            "{}",
            rejection.body_text()
        );

        let browser = authorize_query_rejected("https://app.example", true).expect("redirect");
        let location = browser
            .headers()
            .get(axum::http::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .expect("redirect location");
        assert!(!location.contains(SENTINEL), "{location}");
        assert!(location.starts_with("https://app.example/error?code=invalid_request&message="));

        let api = authorize_query_rejected("https://app.example", false).expect_err("API error");
        assert!(
            matches!(&api, AppError::BadRequest(message) if !message.contains(SENTINEL)),
            "{api:?}"
        );
    }
    include!("oauth_incremental_tests.rs");
    include!("oauth_machine_consent_tests.rs");
}

#[cfg(test)]
#[path = "oauth_registration_tests.rs"]
mod registration_tests;

crate::errors::redacted_debug!(
    TokenRequest,
    TokenResponse,
    GetBindingResponse,
    AuthorizeQuery,
    ConsentDecisionForm,
    AuthorizeResponse,
    PushedAuthorizationRequestResponse
);

impl std::fmt::Debug for IntrospectRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IntrospectRequest").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for RevokeRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RevokeRequest").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for GetBindingQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GetBindingQuery").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for ListBindingsByExternalSubjectQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ListBindingsByExternalSubjectQuery")
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for PushedAuthorizationRequestForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushedAuthorizationRequestForm")
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod credential_debug_tests {
    use super::*;
    #[test]
    fn binding_response_debug_redacts_the_issued_id_and_preserves_json() {
        let sentinel = "bnd_test-distinctive-binding-728a";
        let response = GetBindingResponse {
            binding_id: sentinel.to_owned(),
            client_id: "test-client".into(),
            nyx_subject: "test-subject".into(),
            external_subject_ref: None,
            scopes: vec![],
            created_at: "2026-01-01T00:00:00Z".into(),
            last_used_at: None,
            revoked: false,
        };
        assert!(!format!("{response:?}").contains(sentinel));
        assert!(!format!("{response:#?}").contains(sentinel));
        assert_eq!(
            serde_json::to_value(response).unwrap()["binding_id"],
            sentinel
        );
    }

    #[test]
    fn authorization_debug_redacts_codes_and_one_time_handles() {
        let marker = "test-sensitive-handle-429";
        let query: AuthorizeQuery = serde_json::from_value(serde_json::json!({
            "client_id": "fixture", "request_uri": marker,
        }))
        .unwrap();
        let consent: ConsentDecisionForm = serde_json::from_value(serde_json::json!({
            "response_type": "code", "client_id": "fixture", "redirect_uri": "https://client.test",
            "decision": "allow", "consent_request": marker,
        }))
        .unwrap();
        let redirect = AuthorizeResponse {
            redirect_url: format!("https://client.test/?code={marker}"),
        };
        let pushed = PushedAuthorizationRequestResponse {
            request_uri: marker.to_owned(),
            expires_in: 60,
        };
        for value in [&query as &dyn std::fmt::Debug, &consent, &redirect, &pushed] {
            assert!(!format!("{value:?}").contains(marker));
            assert!(!format!("{value:#?}").contains(marker));
        }
        assert_eq!(
            serde_json::to_value(&redirect).unwrap()["redirect_url"],
            redirect.redirect_url
        );
        assert_eq!(
            serde_json::to_value(&pushed).unwrap()["request_uri"],
            marker
        );
    }

    #[test]
    fn basic_and_form_secrets_keep_their_exact_value_and_errors() {
        let marker = "dummy+secret:421";
        let mut headers = HeaderMap::new();
        let mut set_basic = |value: &str| {
            let encoded = base64::engine::general_purpose::STANDARD.encode(value);
            headers.insert(
                header::AUTHORIZATION,
                format!("Basic {encoded}").parse().unwrap(),
            );
            parse_basic_client_credentials(&headers)
        };
        let (client, secret) = set_basic("client:dummy%2Bsecret%3A421").unwrap().unwrap();
        let secret: Zeroizing<String> = secret;
        assert_eq!(client, "client");
        assert_eq!(secret.as_str(), marker);
        let invalid = set_basic("client:dummy+secret:421%FF").unwrap_err();
        assert!(
            matches!(&invalid, AppError::Unauthorized(message) if message == "Invalid client credentials")
        );
        assert!(!format!("{invalid} {invalid:?}").contains(marker));

        let form: RevokeRequest = serde_urlencoded::from_str(
            "token=t&client_id=client&client_secret=dummy%2Bsecret%3A421",
        )
        .unwrap();
        assert_eq!(form.client_secret.unwrap().as_str(), marker);
    }

    #[test]
    fn introspection_and_revocation_debug_redact_bearer_and_client_secrets() {
        let secret = "distinctive-oauth-diagnostic-secret-28a4";
        let value = serde_json::json!({"token":secret,"client_id":"client","client_secret":secret});
        let introspect: IntrospectRequest = serde_json::from_value(value.clone()).unwrap();
        let revoke: RevokeRequest = serde_json::from_value(value).unwrap();
        assert!(!format!("{introspect:?}").contains(secret));
        assert!(!format!("{revoke:?}").contains(secret));
    }
}
