use std::net::SocketAddr;

use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use validator::{Validate, ValidationError};
use zeroize::Zeroizing;

use mongodb::bson::doc;

use crate::AppState;
use crate::errors::{AppError, AppResult};
#[cfg(test)]
use crate::models::user::{COLLECTION_NAME as USERS, User};
use crate::mw::auth::{ACCESS_TOKEN_COOKIE_NAME, AuthUser, SESSION_COOKIE_NAME};
use crate::mw::rate_limit::AuditIp;
use crate::services::{
    audit_service, auth_service, feature_flag_service, invite_code_service, registration_email,
    token_service,
};
use crate::telemetry::{TelemetryContext, TelemetryEvent, emit_event, hash_short_id};

// --- Request / Response types ---

#[derive(Deserialize, Validate)]
pub struct RegisterRequest {
    #[validate(email(message = "Invalid email address"))]
    pub email: String,
    #[validate(length(
        min = 8,
        max = 128,
        message = "Password must be between 8 and 128 characters"
    ))]
    pub password: String,
    /// Required when the invitation-code feature flag is enabled.
    #[serde(default)]
    pub invite_code: Option<String>,
    pub display_name: Option<String>,
    #[serde(default)]
    pub from_mobile: bool,
}

#[derive(Debug, Serialize)]
pub struct RegisterResponse {
    pub user_id: String,
    pub message: String,
    pub email_verification_enabled: bool,
}

impl RegisterResponse {
    fn new(user_id: String, email_verification_enabled: bool) -> Self {
        let message = if email_verification_enabled {
            "If a new account was created, check your inbox for a verification link."
        } else {
            "Registration processed. You can now sign in."
        };
        Self {
            user_id,
            message: message.to_string(),
            email_verification_enabled,
        }
    }
}

#[derive(Deserialize, Validate)]
pub struct LoginRequest {
    #[validate(email(message = "Invalid email address"))]
    pub email: String,
    #[validate(length(max = 128, message = "Password too long"))]
    pub password: String,
    pub mfa_code: Option<String>,
    pub client: Option<String>,
}

#[derive(Serialize)]
pub struct LoginResponse {
    pub user_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
}

#[derive(Serialize)]
pub struct RefreshResponse {
    pub access_token: String,
    pub expires_in: i64,
    pub refresh_token: String,
}

#[derive(Debug, Serialize)]
pub struct LogoutResponse {
    pub message: String,
}

pub(crate) const REFRESH_TOKEN_COOKIE_NAME: &str = "nyx_refresh_token";

const WEB_CLIENT_KIND: &str = "web";
const MOBILE_CLIENT_KIND: &str = "mobile";
const TOKEN_CLIENT_KIND: &str = "token";
const CLI_CLIENT_KIND: &str = "cli";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuthClientMode {
    BrowserSession,
    TokenClient,
}

// --- Helper functions ---

/// Extract the User-Agent header.
pub(crate) fn extract_user_agent(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(String::from)
}

/// Lowercase domain portion of an email (everything after the last `@`).
/// Returns `None` when the email is empty or has no `@`. Public so the
/// signup telemetry path can populate `user.signed_up.email_domain`
/// without leaking the full address through the egress scrubber.
pub(crate) fn extract_email_domain(email: &str) -> Option<String> {
    email
        .rsplit_once('@')
        .map(|(_, domain)| domain.trim().to_lowercase())
        .filter(|d| !d.is_empty())
}

/// Bare host portion of the HTTP `Referer` header. Strips scheme, path,
/// query, and any port suffix so that referer URLs with PII in path or
/// query never reach telemetry. Returns `None` when the header is
/// missing, malformed, or carries no host.
pub(crate) fn extract_referrer_domain(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::REFERER).and_then(|v| v.to_str().ok())?;
    // Tolerate scheme-relative (`//host/...`) and bare-host references.
    let after_scheme = raw
        .find("://")
        .map(|i| &raw[i + 3..])
        .unwrap_or(raw.strip_prefix("//").unwrap_or(raw));
    let host = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .split('@')
        .next_back()
        .unwrap_or("");
    let host = host.split(':').next().unwrap_or("").trim().to_lowercase();
    if host.is_empty() { None } else { Some(host) }
}

fn resolve_cli_session_user_agent(
    client_ua: Option<String>,
    headers: &HeaderMap,
) -> Option<String> {
    client_ua
        .map(|ua| ua.trim().to_string())
        .filter(|ua| !ua.is_empty())
        .or_else(|| extract_user_agent(headers))
}

fn validate_cli_user_agent(client_ua: &str) -> Result<(), ValidationError> {
    if client_ua.chars().any(|ch| ch.is_ascii_control()) {
        return Err(ValidationError::new("cli_user_agent_control_chars"));
    }

    Ok(())
}

fn parse_cli_token_request_body(body: Bytes) -> AppResult<Option<CliTokenRequest>> {
    if body.is_empty() {
        return Ok(None);
    }

    let request: CliTokenRequest = serde_json::from_slice(&body)
        .map_err(|_| AppError::BadRequest("Invalid CLI token request body".to_string()))?;
    request
        .validate()
        .map_err(|e| AppError::ValidationError(e.to_string()))?;

    Ok(Some(request))
}

/// Build a Set-Cookie header value for an HttpOnly cookie with explicit SameSite policy.
/// The Secure flag is set based on the deployment environment.
/// When `domain` is provided, includes `Domain=<value>` for cross-subdomain sharing.
pub(crate) fn build_cookie_with_same_site(
    name: &str,
    value: &str,
    max_age_secs: i64,
    path: &str,
    secure: bool,
    domain: Option<&str>,
    same_site: &str,
) -> String {
    let secure_flag = if secure { "; Secure" } else { "" };
    let domain_attr = domain.map(|d| format!("; Domain={d}")).unwrap_or_default();
    format!(
        "{}={}; HttpOnly; SameSite={}; Path={}; Max-Age={}{}{}",
        name, value, same_site, path, max_age_secs, secure_flag, domain_attr
    )
}

/// Build a Set-Cookie header value for an HttpOnly, SameSite=Lax cookie.
/// The Secure flag is set based on the deployment environment.
/// When `domain` is provided, includes `Domain=<value>` for cross-subdomain sharing.
pub(crate) fn build_cookie(
    name: &str,
    value: &str,
    max_age_secs: i64,
    path: &str,
    secure: bool,
    domain: Option<&str>,
) -> String {
    build_cookie_with_same_site(name, value, max_age_secs, path, secure, domain, "Lax")
}

/// Build a cookie-clearing header value with explicit SameSite policy.
/// When `domain` is provided, includes `Domain=<value>` so the browser clears
/// the correct cross-subdomain cookie.
pub(crate) fn clear_cookie_with_same_site(
    name: &str,
    path: &str,
    secure: bool,
    domain: Option<&str>,
    same_site: &str,
) -> String {
    let secure_flag = if secure { "; Secure" } else { "" };
    let domain_attr = domain.map(|d| format!("; Domain={d}")).unwrap_or_default();
    format!(
        "{}=; HttpOnly; SameSite={}; Path={}; Max-Age=0{}{}",
        name, same_site, path, secure_flag, domain_attr
    )
}

/// Build a SameSite=Lax cookie-clearing header value.
pub(crate) fn clear_cookie(name: &str, path: &str, secure: bool, domain: Option<&str>) -> String {
    clear_cookie_with_same_site(name, path, secure, domain, "Lax")
}

pub(crate) fn append_set_cookie(
    response_headers: &mut HeaderMap,
    cookie_value: String,
) -> AppResult<()> {
    response_headers.append(
        header::SET_COOKIE,
        cookie_value
            .parse()
            .map_err(|_| AppError::Internal("Failed to build cookie header".to_string()))?,
    );
    Ok(())
}

pub(crate) fn clear_legacy_auth_cookies(
    response_headers: &mut HeaderMap,
    secure: bool,
    domain: Option<&str>,
) -> AppResult<()> {
    append_set_cookie(
        response_headers,
        clear_cookie(ACCESS_TOKEN_COOKIE_NAME, "/", secure, domain),
    )?;
    append_set_cookie(
        response_headers,
        clear_cookie(
            REFRESH_TOKEN_COOKIE_NAME,
            "/api/v1/auth/refresh",
            secure,
            domain,
        ),
    )?;
    Ok(())
}

pub(crate) fn apply_browser_session_cookies(
    response_headers: &mut HeaderMap,
    session_token: &str,
    secure: bool,
    domain: Option<&str>,
) -> AppResult<()> {
    append_set_cookie(
        response_headers,
        build_cookie(
            SESSION_COOKIE_NAME,
            session_token,
            token_service::SESSION_TTL_SECS,
            "/",
            secure,
            domain,
        ),
    )?;
    // Readable presentation hint, scoped to this host even before cookie
    // isolation is activated. It carries no authentication material.
    append_set_cookie(response_headers, app_entry_hint_cookie(secure, false))?;
    clear_legacy_auth_cookies(response_headers, secure, domain)
}

fn app_entry_hint_cookie(secure: bool, clear: bool) -> String {
    let name = if secure {
        "__Host-nyx_app_hint"
    } else {
        "nyxid_app_hint"
    };
    let value = if clear { "" } else { "1" };
    let max_age = if clear {
        0
    } else {
        token_service::SESSION_TTL_SECS
    };
    let secure_flag = if secure { "; Secure" } else { "" };
    format!("{name}={value}; Path=/; SameSite=Lax; Max-Age={max_age}{secure_flag}")
}

fn looks_like_browser_request(headers: &HeaderMap) -> bool {
    headers.contains_key(header::ORIGIN)
        || headers.contains_key(header::REFERER)
        || headers.contains_key("sec-fetch-site")
        || headers.contains_key("sec-fetch-mode")
        || headers.contains_key("sec-fetch-dest")
}

pub(crate) fn resolve_auth_client_mode(
    headers: &HeaderMap,
    explicit_client: Option<&str>,
) -> AuthClientMode {
    let normalized_client = explicit_client
        .map(str::trim)
        .filter(|client| !client.is_empty());

    match normalized_client {
        Some(client) if client.eq_ignore_ascii_case(WEB_CLIENT_KIND) => {
            AuthClientMode::BrowserSession
        }
        Some(client)
            if client.eq_ignore_ascii_case(MOBILE_CLIENT_KIND)
                || client.eq_ignore_ascii_case(CLI_CLIENT_KIND)
                || client.eq_ignore_ascii_case(TOKEN_CLIENT_KIND) =>
        {
            AuthClientMode::TokenClient
        }
        _ if looks_like_browser_request(headers) => AuthClientMode::BrowserSession,
        _ => AuthClientMode::TokenClient,
    }
}

// --- Handlers ---

/// POST /api/v1/auth/register
///
/// Create a password account and dispatch verification when delivery is configured.
pub async fn register(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<RegisterRequest>,
) -> AppResult<Json<RegisterResponse>> {
    if !state.config.email_auth_enabled {
        return Err(AppError::EmailSignupDisabled);
    }

    body.validate()
        .map_err(|e| AppError::ValidationError(e.to_string()))?;
    let email_verification_enabled = registration_email::enabled(&state.config);

    // When the invite-code gate is enabled, an invite code is mandatory and
    // we reserve one slot up front. When it is disabled (public launch),
    // any invite code the client sent is ignored and registration proceeds
    // without reserving anything.
    let invite_reservation = if feature_flag_service::invitation_code_required(&state.db).await? {
        let raw_code = body
            .invite_code
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::ValidationError("Invite code is required".to_string()))?;
        match invite_code_service::reserve_invite_code(&state.db, raw_code, &body.email).await {
            Ok(id) => Some(id),
            // Enumeration-safe: treat an already-redeemed code as if the
            // email address simply doesn't exist yet. Return the same
            // fake-success response used for duplicate-email registrations so
            // callers cannot distinguish "code used" from "email unknown".
            // Nothing was reserved, so there is nothing to release. We mirror
            // the duplicate-email path's audit side-effect (and add a warn) so
            // the two paths are indistinguishable AND the reuse attempt is
            // still recorded for audit/monitoring.
            Err(AppError::InviteCodeAlreadyRedeemed) => {
                tracing::warn!("Registration attempt with an already-redeemed invite code");
                let fake_user_id = uuid::Uuid::new_v4().to_string();
                audit_service::log_async(
                    state.db.clone(),
                    Some(fake_user_id.clone()),
                    "register".to_string(),
                    Some(serde_json::json!({ "email": body.email })),
                    AuditIp::resolve(&headers, Some(peer), &state.config.trusted_proxy_ips).0,
                    extract_user_agent(&headers),
                    None,
                    None,
                );
                return Ok(Json(RegisterResponse::new(
                    fake_user_id,
                    email_verification_enabled,
                )));
            }
            Err(e) => return Err(e),
        }
    } else {
        None
    };

    let register_result = auth_service::register_user(
        &state.db,
        &body.email,
        &body.password,
        body.display_name.as_deref(),
        invite_reservation.as_ref(),
        state.config.auto_verify_email,
    )
    .await;

    let result = match register_result {
        Ok(r) if r.actually_created => r,
        // The two arms below silently no-op the invite-code accounting:
        // `Ok(_)` is the email-enumeration-protection fake-success branch
        // (no real user was created); `Err(_)` is a downstream failure.
        // In both cases we release the reservation and do NOT emit
        // `invite.code_redeemed` — only an actually-redeemed code counts.
        Ok(r) => {
            // Email already existed: the service returned a fake-success to
            // prevent enumeration. The invite code slot (if any) was never
            // actually used, so release it before returning the fake
            // result to the caller.
            if let Some(ref code_id) = invite_reservation {
                invite_code_service::release_reservation(&state.db, code_id).await;
            }
            r
        }
        Err(e) => {
            // Registration failed for another reason (hash, DB write, etc).
            // Release any reservation before surfacing the error.
            if let Some(ref code_id) = invite_reservation {
                invite_code_service::release_reservation(&state.db, code_id).await;
            }
            return Err(e);
        }
    };

    let invite_code_id = invite_reservation
        .as_ref()
        .map(|r| r.invite_code_id.as_str());

    audit_service::log_async(
        state.db.clone(),
        Some(result.user_id.clone()),
        "register".to_string(),
        Some(serde_json::json!({ "email": body.email })),
        AuditIp::resolve(&headers, Some(peer), &state.config.trusted_proxy_ips).0,
        extract_user_agent(&headers),
        None,
        None,
    );
    if email_verification_enabled && let Some(token) = result.email_verification_token {
        registration_email::dispatch(
            &state.shutdown,
            &state.config,
            body.email.to_lowercase(),
            token,
            body.from_mobile,
        );
    }

    // Telemetry: user.signed_up. Pre-auth path, so surface comes from
    // the `X-NyxID-Client` header rather than from `AuthUser`.
    let tele = TelemetryContext::pre_auth(&headers);

    // Skip telemetry on the fake-success enumeration-protection branch:
    // `result.actually_created` is false there and no real user exists.
    // Emitting would inflate signup counts with phantom users.
    if result.actually_created {
        let invite_code_id_hash = invite_code_id.map(hash_short_id);
        let source = if invite_code_id.is_some() {
            "invite_code".to_string()
        } else {
            "direct".to_string()
        };
        crate::telemetry::observe_and_emit(
            &state,
            &result.user_id,
            None,
            &tele,
            TelemetryEvent::UserSignedUp {
                method: "email".to_string(),
                source,
                email_domain: extract_email_domain(&body.email),
                invite_code_id: invite_code_id_hash,
                referrer_domain: extract_referrer_domain(&headers),
                via_org: None,
                invite_code_used: invite_code_id.is_some(),
            },
        )
        .await;

        // Emit `invite.code_redeemed` after the user is actually created so
        // the funnel (`invite.code_generated` → `invite.code_redeemed`)
        // counts only successful conversions. Metadata is best-effort:
        // a missing fetch result drops the event rather than fabricating
        // placeholder ids.
        if let Some(code_id) = invite_code_id
            && let Some(meta) = invite_code_service::fetch_telemetry_meta(&state.db, code_id).await
        {
            let days = (chrono::Utc::now() - meta.created_at).num_days().max(0) as u64;
            emit_event(
                state.telemetry.as_deref(),
                &result.user_id,
                None,
                &tele,
                TelemetryEvent::InviteCodeRedeemed {
                    code_id: hash_short_id(code_id),
                    created_by_user_id: hash_short_id(&meta.created_by),
                    days_to_redemption: days,
                },
            )
            .await;
        }
    }

    Ok(Json(RegisterResponse::new(
        result.user_id,
        email_verification_enabled,
    )))
}

/// POST /api/v1/auth/login
///
/// Authenticate with email and password. If MFA is enabled, returns a
/// 403 with mfa_required unless a valid mfa_code is provided.
/// On success, sets HttpOnly cookies and returns the access token.
pub async fn login_http(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<LoginRequest>,
) -> AppResult<Response> {
    let cookie_challenge = state.config.browser_sso.isolated_cookies
        && resolve_auth_client_mode(&headers, body.client.as_deref())
            == AuthClientMode::BrowserSession;
    if cookie_challenge {
        crate::mw::browser_cookies::require_frontend(&state.config, &headers, peer)?;
    }
    match login(State(state), ConnectInfo(peer), headers, Json(body)).await {
        Ok(result) => Ok(result.into_response()),
        Err(AppError::MfaRequired { session_token }) if cookie_challenge => {
            let mut error = AppError::MfaRequired {
                session_token: String::new(),
            }
            .response_body();
            error.session_token = None;
            let mut response = (axum::http::StatusCode::FORBIDDEN, Json(error)).into_response();
            append_set_cookie(
                response.headers_mut(),
                super::mfa::mfa_challenge_cookie(&session_token, true, None),
            )?;
            Ok(crate::mw::browser_cookies::private_response(response))
        }
        Err(error) => Err(error),
    }
}

pub async fn login(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<LoginRequest>,
) -> AppResult<(HeaderMap, Json<LoginResponse>)> {
    body.validate()
        .map_err(|error| AppError::ValidationError(error.to_string()))?;
    let user = auth_service::authenticate_user(&state.db, &body.email, &body.password).await?;
    finish_password_login(state, peer, headers, body, user).await
}

pub(crate) async fn finish_password_login(
    state: AppState,
    peer: SocketAddr,
    headers: HeaderMap,
    body: LoginRequest,
    user: crate::models::user::User,
) -> AppResult<(HeaderMap, Json<LoginResponse>)> {
    let mut mfa_completion = None;
    let client_mode = resolve_auth_client_mode(&headers, body.client.as_deref());
    // Check MFA requirement
    if user.mfa_enabled {
        match &body.mfa_code {
            Some(code) => {
                // Build the telemetry context eagerly so both failure
                // branches (length abuse + wrong code) can emit the same
                // `mfa.challenge_failed` event before returning the error.
                let tele_mfa = TelemetryContext::pre_auth(&headers);

                // Share the bounded TOTP/legacy/new recovery-code contract.
                if !crate::services::mfa_service::valid_login_code(code) {
                    crate::telemetry::observe_and_emit(
                        &state,
                        &user.id.to_string(),
                        None,
                        &tele_mfa,
                        TelemetryEvent::MfaChallengeFailed {
                            factor_type: "totp".to_string(),
                            reason: "wrong_code".to_string(),
                        },
                    )
                    .await;
                    return Err(AppError::AuthenticationFailed(
                        "Invalid MFA code".to_string(),
                    ));
                }

                let mut factor = crate::services::mfa_service::begin_login_completion(
                    &state.db,
                    &state.encryption_keys,
                    &user.id,
                    code,
                    None,
                )
                .await?;

                if factor.is_none() {
                    crate::telemetry::observe_and_emit(
                        &state,
                        &user.id.to_string(),
                        None,
                        &tele_mfa,
                        TelemetryEvent::MfaChallengeFailed {
                            factor_type: "totp".to_string(),
                            reason: "wrong_code".to_string(),
                        },
                    )
                    .await;
                    return Err(AppError::AuthenticationFailed(
                        "Invalid MFA code".to_string(),
                    ));
                }

                if let Some(completion) = factor.as_mut()
                    && let Err(error) = auth_service::fence_password_proof(
                        &state.db,
                        &user,
                        &mut completion.transaction,
                    )
                    .await
                {
                    factor.take().expect("verified factor").abort().await?;
                    return Err(error);
                }
                mfa_completion = factor;

                // Inline-MFA success: pair with the failure emit above so
                // the MFA funnel sees both outcomes from the
                // single-request `/auth/login` path. The standalone
                // `/auth/mfa/verify` path emits its own success event.
                crate::telemetry::observe_and_emit(
                    &state,
                    &user.id.to_string(),
                    None,
                    &tele_mfa,
                    TelemetryEvent::MfaChallengeSucceeded {
                        factor_type: "totp".to_string(),
                    },
                )
                .await;
            }
            None => {
                // Store a temporary MFA session bound to the user.
                // The temp_token is hashed and stored in the database
                // so the MFA step can be tied to a prior password verification.
                let temp_token = crate::crypto::token::generate_random_token();
                let temp_token_hash = token_service::mfa_challenge_hash(
                    &temp_token,
                    state.config.browser_sso.isolated_cookies
                        && client_mode == AuthClientMode::BrowserSession,
                );

                // Store the MFA session as a short-lived session record
                token_service::create_mfa_pending_session_for_password(
                    &state.db,
                    &user,
                    &temp_token_hash,
                )
                .await?;

                return Err(AppError::MfaRequired {
                    session_token: temp_token,
                });
            }
        }
    }

    let ip = AuditIp::resolve(&headers, Some(peer), &state.config.trusted_proxy_ips).0;
    let ua = extract_user_agent(&headers);

    // Telemetry context is derived here from the X-NyxID-Client headers
    // so both match arms can emit `auth.logged_in` AFTER their
    // state-changing session/token creation succeeds. Emitting
    // before-the-match risked reporting "logged in" on a request that
    // later failed inside `create_session*`.
    let tele_login = TelemetryContext::pre_auth(&headers);
    let secure = state.config.use_secure_cookies();
    let domain = state.config.cookie_domain();
    let mut response_headers = HeaderMap::new();

    match client_mode {
        AuthClientMode::BrowserSession => {
            let mut password_transaction = if mfa_completion.is_none() {
                let mut transaction = state.db.client().start_session().await?;
                transaction
                    .start_transaction()
                    .write_concern(mongodb::options::WriteConcern::majority())
                    .await?;
                if let Err(error) =
                    auth_service::fence_password_proof(&state.db, &user, &mut transaction).await
                {
                    transaction.abort_transaction().await?;
                    return Err(error);
                }
                Some(transaction)
            } else {
                None
            };
            let session_mfa_assured = mfa_completion.is_some();
            let session_result = token_service::create_browser_session(
                &state.db,
                &user.id,
                ip.as_deref(),
                ua.as_deref(),
                mfa_completion
                    .as_mut()
                    .map(|completion| &mut completion.transaction)
                    .or(password_transaction.as_mut()),
                session_mfa_assured,
                None,
                state.config.browser_sso.isolated_cookies,
            )
            .await;
            let session = match session_result {
                Ok(session) => session,
                Err(error) => {
                    if let Some(completion) = mfa_completion {
                        completion.abort().await?;
                    }
                    if let Some(mut transaction) = password_transaction {
                        transaction.abort_transaction().await?;
                    }
                    return Err(error);
                }
            };
            if let Err(error) = apply_browser_session_cookies(
                &mut response_headers,
                &session.session_token,
                secure,
                domain,
            ) {
                if let Some(completion) = mfa_completion {
                    completion.abort().await?;
                }
                if let Some(mut transaction) = password_transaction {
                    transaction.abort_transaction().await?;
                }
                return Err(error);
            }
            if let Some(mut transaction) = password_transaction {
                crate::services::transaction_service::commit(&mut transaction).await?;
            }
            if let Some(completion) = mfa_completion {
                let factor = completion.commit().await?;
                crate::services::mfa_service::notify_recovery_use(&state, &user.id, factor);
            }
            crate::services::billing::schedules::eligibility::after_human_login(
                &state.db, &user.id,
            )
            .await;

            audit_service::log_async(
                state.db.clone(),
                Some(user.id.clone()),
                "login".to_string(),
                Some(serde_json::json!({ "session_id": session.session_id })),
                ip,
                ua,
                None,
                None,
            );

            crate::telemetry::observe_and_emit(
                &state,
                &user.id.to_string(),
                None,
                &tele_login,
                TelemetryEvent::AuthLoggedIn {
                    method: "password".to_string(),
                    mfa_required: body.mfa_code.is_some(),
                },
            )
            .await;

            Ok((
                response_headers,
                Json(LoginResponse {
                    user_id: user.id.to_string(),
                    access_token: None,
                    expires_in: None,
                    refresh_token: None,
                }),
            ))
        }
        AuthClientMode::TokenClient => {
            let session_mfa_assured = mfa_completion.is_some();
            let prepared_result = token_service::prepare_session_tokens_with_assurance(
                &state.db,
                &state.config,
                &state.jwt_keys,
                &user.id,
                ip.as_deref(),
                ua.as_deref(),
                session_mfa_assured,
            )
            .await;
            let prepared = match prepared_result {
                Ok(prepared) => prepared,
                Err(error) => {
                    if let Some(completion) = mfa_completion {
                        completion.abort().await?;
                    }
                    return Err(error);
                }
            };

            let tokens = if let Some(mut completion) = mfa_completion {
                if let Err(error) = token_service::insert_prepared_session(
                    &state.db,
                    &prepared,
                    &mut completion.transaction,
                )
                .await
                {
                    completion.abort().await?;
                    return Err(error);
                }
                let factor = completion.commit().await?;
                crate::services::mfa_service::notify_recovery_use(&state, &user.id, factor);
                prepared.tokens
            } else {
                let mut transaction = state.db.client().start_session().await?;
                transaction
                    .start_transaction()
                    .write_concern(mongodb::options::WriteConcern::majority())
                    .await?;
                if let Err(error) =
                    auth_service::fence_password_proof(&state.db, &user, &mut transaction).await
                {
                    transaction.abort_transaction().await?;
                    return Err(error);
                }
                if let Err(error) =
                    token_service::insert_prepared_session(&state.db, &prepared, &mut transaction)
                        .await
                {
                    transaction.abort_transaction().await?;
                    return Err(error);
                }
                crate::services::transaction_service::commit(&mut transaction).await?;
                prepared.tokens
            };
            crate::services::billing::schedules::eligibility::after_human_login(
                &state.db, &user.id,
            )
            .await;
            audit_service::log_async(
                state.db.clone(),
                Some(user.id.clone()),
                "login".to_string(),
                Some(serde_json::json!({ "session_id": tokens.session_id })),
                ip,
                ua,
                None,
                None,
            );

            crate::telemetry::observe_and_emit(
                &state,
                &user.id.to_string(),
                None,
                &tele_login,
                TelemetryEvent::AuthLoggedIn {
                    method: "password".to_string(),
                    mfa_required: body.mfa_code.is_some(),
                },
            )
            .await;

            Ok((
                response_headers,
                Json(LoginResponse {
                    user_id: user.id.to_string(),
                    access_token: Some(tokens.access_token),
                    expires_in: Some(tokens.access_expires_in),
                    refresh_token: Some(tokens.refresh_token),
                }),
            ))
        }
    }
}

/// POST /api/v1/auth/logout
///
/// Revoke the current session and clear all auth cookies.
pub async fn logout(
    State(state): State<AppState>,
    ConnectInfo(_peer): ConnectInfo<SocketAddr>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    _headers: HeaderMap,
) -> AppResult<(HeaderMap, Json<LogoutResponse>)> {
    if let Some(session_id) = auth_user.session_id {
        token_service::revoke_session(
            &state.db,
            &session_id.to_string(),
            token_service::RevocationReason::Logout,
            Some(&state.mcp_sessions),
        )
        .await?;
    }

    emit_event(
        state.telemetry.as_deref(),
        &auth_user.user_id.to_string(),
        auth_user.api_key_id.as_deref(),
        &tele,
        TelemetryEvent::AuthLoggedOut,
    )
    .await;

    audit_service::log_for_user(state.db.clone(), &auth_user, "logout", None);

    let secure = state.config.use_secure_cookies();
    let domain = state.config.cookie_domain();

    let mut response_headers = HeaderMap::new();
    response_headers.insert(
        header::SET_COOKIE,
        clear_cookie(SESSION_COOKIE_NAME, "/", secure, domain)
            .parse()
            .map_err(|_| AppError::Internal("Failed to build cookie header".to_string()))?,
    );
    append_set_cookie(&mut response_headers, app_entry_hint_cookie(secure, true))?;
    response_headers.append(
        header::SET_COOKIE,
        clear_cookie(ACCESS_TOKEN_COOKIE_NAME, "/", secure, domain)
            .parse()
            .map_err(|_| AppError::Internal("Failed to build cookie header".to_string()))?,
    );
    response_headers.append(
        header::SET_COOKIE,
        clear_cookie(
            REFRESH_TOKEN_COOKIE_NAME,
            "/api/v1/auth/refresh",
            secure,
            domain,
        )
        .parse()
        .map_err(|_| AppError::Internal("Failed to build cookie header".to_string()))?,
    );

    Ok((
        response_headers,
        Json(LogoutResponse {
            message: "Logged out successfully".to_string(),
        }),
    ))
}

/// Optional JSON body for /auth/refresh — mobile clients send the refresh
/// token in the body since HttpOnly cookies are unreliable outside browsers.
#[derive(Deserialize, Default)]
pub struct RefreshRequest {
    pub refresh_token: Option<String>,
}

/// POST /api/v1/auth/refresh
///
/// Exchange a refresh token for a new access token for token-based clients.
/// Browser sessions do not use this endpoint.
pub async fn refresh(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<RefreshRequest>>,
) -> AppResult<(HeaderMap, Json<RefreshResponse>)> {
    let refresh_token = body
        .and_then(|payload| payload.0.refresh_token)
        .filter(|token| !token.trim().is_empty())
        .ok_or_else(|| AppError::Unauthorized("No refresh token provided".to_string()))?;

    let tokens = token_service::refresh_tokens(
        &state.db,
        &state.config,
        &state.jwt_keys,
        &refresh_token,
        Some(&state.mcp_sessions),
        None,
    )
    .await?;

    // Telemetry: auth.token_refreshed. Pre-auth path (no AuthUser),
    // so we decode the newly-issued access token to get the user id.
    if let Ok(claims) =
        crate::crypto::jwt::verify_token(&state.jwt_keys, &state.config, &tokens.access_token)
    {
        let tele = TelemetryContext::pre_auth(&headers);
        emit_event(
            state.telemetry.as_deref(),
            &claims.sub,
            None,
            &tele,
            TelemetryEvent::AuthTokenRefreshed,
        )
        .await;
    }

    Ok((
        HeaderMap::new(),
        Json(RefreshResponse {
            access_token: tokens.access_token,
            expires_in: tokens.access_expires_in,
            refresh_token: tokens.refresh_token,
        }),
    ))
}

async fn require_verifier_attempt(
    state: &AppState,
    headers: &HeaderMap,
    peer: SocketAddr,
    namespace: &str,
) -> AppResult<()> {
    let ip = super::login_client_context::resolve_client_ip(headers, peer, state)?;
    let db = crate::services::transaction_service::durable_database(&state.db);
    let admission = crate::services::coordination_service::RateWindowStore::admit(
        &db,
        namespace,
        &ip.to_string(),
        5,
        std::time::Duration::from_secs(60),
    )
    .await?;
    if admission.allowed {
        return Ok(());
    }
    let delay = (admission.reset_at - chrono::Utc::now())
        .num_milliseconds()
        .max(1);
    Err(AppError::RateLimitedWithRetry {
        retry_after: (delay as u64).div_ceil(1000),
    })
}

// --- Verify Email ---

#[derive(Deserialize)]
pub struct VerifyEmailRequest {
    pub token: String,
}

#[derive(Debug, Serialize)]
pub struct VerifyEmailResponse {
    pub message: String,
}

/// POST /api/v1/auth/verify-email
///
/// Verify a user's email address using the token sent during registration.
pub async fn verify_email(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<VerifyEmailRequest>,
) -> AppResult<Json<VerifyEmailResponse>> {
    require_verifier_attempt(&state, &headers, peer, "verify_email_ip").await?;
    let user_id = auth_service::verify_email(
        &state.db,
        &body.token,
        state.config.auth_verification_legacy_cutoff_at,
    )
    .await?;

    // Telemetry: user.email_verified. Pre-auth path (token-gated), so
    // surface comes from the `X-NyxID-Client` header.
    let tele = TelemetryContext::pre_auth(&headers);
    crate::telemetry::observe_and_emit(
        &state,
        &user_id,
        None,
        &tele,
        TelemetryEvent::UserEmailVerified,
    )
    .await;

    Ok(Json(VerifyEmailResponse {
        message: "Email verified successfully".to_string(),
    }))
}

// --- Forgot Password ---

#[derive(Debug, Deserialize, Validate)]
pub struct ForgotPasswordRequest {
    #[validate(email(message = "Invalid email address"))]
    pub email: String,
}

#[derive(Debug, Serialize)]
pub struct ForgotPasswordResponse {
    pub message: String,
}

/// POST /api/v1/auth/forgot-password
///
/// Initiate a password reset flow. Always returns success to prevent
/// email enumeration.
pub async fn forgot_password(
    State(state): State<AppState>,
    Json(body): Json<ForgotPasswordRequest>,
) -> AppResult<Json<ForgotPasswordResponse>> {
    body.validate()
        .map_err(|e| AppError::ValidationError(e.to_string()))?;

    // Always return success to prevent email enumeration
    let _token = auth_service::initiate_password_reset(&state.db, &body.email).await?;

    // Delivery remains an operator integration concern. Reset material must
    // never enter tracing, including development builds.
    // TODO(telemetry): blocked — see TELEMETRY.md §6.5 (auth.password_reset_requested).
    // `initiate_password_reset` returns `Option<String>` (the bare reset token)
    // and intentionally does not reveal whether the email matched a user,
    // so we have no `user_id` to use as distinct_id without a service
    // refactor. Emitting here would require changing the service to return
    // the user_id alongside the token, which is explicitly out of scope for
    // this sweep per the Part-2 hard scope rule.

    Ok(Json(ForgotPasswordResponse {
        message: "If that email exists, a password reset link has been sent.".to_string(),
    }))
}

// --- Reset Password ---

#[derive(Deserialize)]
pub struct ResetPasswordRequest {
    pub token: Zeroizing<String>,
    pub new_password: Zeroizing<String>,
}

#[derive(Debug, Serialize)]
pub struct ResetPasswordResponse {
    pub message: String,
}

/// POST /api/v1/auth/reset-password
///
/// Complete a password reset using the token and a new password.
pub async fn reset_password(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<ResetPasswordRequest>,
) -> AppResult<Json<ResetPasswordResponse>> {
    require_verifier_attempt(&state, &headers, peer, "reset_password_ip").await?;
    auth_service::reset_password(&state.db, &body.token, &body.new_password).await?;

    // TODO(telemetry): blocked — see TELEMETRY.md §6.5 (auth.password_reset_completed).
    // `auth_service::reset_password` returns `AppResult<()>` and the handler
    // has no `AuthUser` (pre-auth path), so we have no `user_id` to use as
    // distinct_id. Emitting here would require changing the service to
    // return the user_id, which is explicitly out of scope for this sweep.

    Ok(Json(ResetPasswordResponse {
        message: "Password has been reset successfully".to_string(),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangePasswordRequest {
    pub current_password: Zeroizing<String>,
    pub new_password: Zeroizing<String>,
}

/// POST /api/v1/auth/password/change
pub async fn change_password(
    State(state): State<AppState>,
    user: AuthUser,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<ChangePasswordRequest>,
) -> AppResult<Json<ResetPasswordResponse>> {
    super::login_client_context::require_first_party_human(&user)?;
    let ip = super::login_client_context::resolve_client_ip(&headers, peer, &state)?;
    if !state.password_change_ip_limiter.check_shared(ip).await? {
        return Err(AppError::RateLimited);
    }
    let user_id = user.user_id.to_string();
    if !state
        .password_change_user_limiter
        .check_shared(&user_id)
        .await?
    {
        return Err(AppError::RateLimited);
    }
    let current_session_id = user.session_id.map(|id| id.to_string());
    let other_sessions_revoked = auth_service::change_password(
        &state.db,
        &user_id,
        current_session_id.as_deref(),
        body.current_password,
        body.new_password,
    )
    .await?;
    audit_service::log_async(
        state.db.clone(),
        Some(user_id),
        "password_changed".into(),
        Some(serde_json::json!({
            "current_session_retained": current_session_id.is_some(),
            "other_sessions_revoked": other_sessions_revoked,
        })),
        Some(ip.to_string()),
        extract_user_agent(&headers),
        None,
        None,
    );
    Ok(Json(ResetPasswordResponse {
        message: "Password changed successfully. Other sessions have been signed out.".into(),
    }))
}

// --- Bootstrap Setup ---

#[derive(Deserialize, Validate)]
pub struct SetupRequest {
    #[validate(email(message = "Invalid email address"))]
    pub email: String,
    #[validate(length(
        min = 8,
        max = 128,
        message = "Password must be between 8 and 128 characters"
    ))]
    pub password: String,
    pub display_name: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SetupResponse {
    pub user_id: String,
    pub message: String,
}

/// POST /api/v1/auth/setup
///
/// One-time bootstrap endpoint to create the initial admin user.
/// Only works when the users collection is empty. After the first admin
/// is created, this endpoint returns 403 Forbidden.
pub async fn setup(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<SetupRequest>,
) -> AppResult<Json<SetupResponse>> {
    use subtle::ConstantTimeEq;
    let authorized = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
        .zip(state.config.admin_setup_secret_hash.as_ref())
        .is_some_and(|((_, token), expected)| {
            crate::crypto::token::hash_token(token)
                .as_bytes()
                .ct_eq(expected.as_bytes())
                .into()
        });
    if !authorized {
        return Err(AppError::Forbidden(
            "Initial admin setup requires the operator credential".into(),
        ));
    }
    body.validate()
        .map_err(|e| AppError::ValidationError(e.to_string()))?;
    let user_id = crate::services::admin_user_service::bootstrap_admin(
        &state.db,
        &body.email,
        &body.password,
        body.display_name.as_deref(),
    )
    .await?;

    audit_service::log_async(
        state.db.clone(),
        Some(user_id.clone()),
        "admin_setup".to_string(),
        Some(serde_json::json!({
            "email": body.email,
            "method": "bootstrap"
        })),
        AuditIp::resolve(&headers, Some(peer), &state.config.trusted_proxy_ips).0,
        extract_user_agent(&headers),
        None,
        None,
    );
    record_billing_wallet_setup_after_user_create(&state, &user_id).await;

    tracing::info!(user_id = %user_id, email = %body.email, "Initial admin created via bootstrap");

    Ok(Json(SetupResponse {
        user_id,
        message: "Admin account created successfully.".to_string(),
    }))
}

async fn record_billing_wallet_setup_after_user_create(state: &AppState, user_id: &str) {
    // Public/invited signup already committed its obligation with the user.
    // Bootstrap and older writers also recover through durable discovery. All
    // provider work belongs to the gated lifecycle worker, outside this request.
    Box::pin(crate::services::billing::wallet_setup::after_human_login(
        &state.db, user_id,
    ))
    .await;
}

/// POST /api/v1/auth/cli-token
///
/// Issue an access token and refresh token for the CLI. Requires cookie-based
/// session auth (used by the `/cli-auth` frontend page after browser login).
///
/// The `client_ua` field in the request body carries the CLI's own User-Agent
/// string through the browser round-trip so the session is recorded as a CLI
/// session rather than a browser session.
pub async fn cli_token(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    auth_user: AuthUser,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<impl IntoResponse> {
    super::login_client_context::require_first_party_human(&auth_user)?;
    let request = parse_cli_token_request_body(body)?;
    let challenge = request
        .as_ref()
        .and_then(|body| body.code_challenge.as_deref());
    let method = request
        .as_ref()
        .and_then(|body| body.code_challenge_method.as_deref());
    if (challenge.is_some() || method.is_some())
        && !(method == Some("S256")
            && challenge.is_some_and(crate::services::mobile_social_service::valid_challenge))
    {
        return Err(AppError::ValidationError(
            "Invalid CLI sign-in challenge".into(),
        ));
    }
    let client_ua = request.as_ref().and_then(|body| body.client_ua.clone());

    let user_id_str = auth_user.user_id.to_string();
    let user_agent = resolve_cli_session_user_agent(client_ua, &headers);

    if let Some(challenge) = challenge {
        let prepared = token_service::prepare_derived_session_tokens(
            &state.db,
            &state.config,
            &state.jwt_keys,
            &user_id_str,
            AuditIp::resolve(&headers, Some(peer), &state.config.trusted_proxy_ips)
                .0
                .as_deref(),
            user_agent.as_deref(),
            auth_user.derived_mfa_authority(),
        )
        .await?;
        let code = crate::services::mobile_social_service::issue_code_for(
            &state.db,
            &state.encryption_keys,
            prepared,
            &user_id_str,
            challenge,
            crate::services::mobile_social_service::DeliveryPurpose::Cli,
        )
        .await?;
        crate::services::billing::schedules::eligibility::after_human_login(
            &state.db,
            &user_id_str,
        )
        .await;
        return Ok((
            [(header::CACHE_CONTROL, "no-store")],
            Json(serde_json::json!({"code": code})),
        )
            .into_response());
    }

    let tokens = token_service::create_derived_session_tokens(
        &state.db,
        &state.config,
        &state.jwt_keys,
        &user_id_str,
        AuditIp::resolve(&headers, Some(peer), &state.config.trusted_proxy_ips)
            .0
            .as_deref(),
        user_agent.as_deref(),
        auth_user.derived_mfa_authority(),
    )
    .await?;

    crate::services::billing::schedules::eligibility::after_human_login(&state.db, &user_id_str)
        .await;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(CliTokenResponse {
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
        }),
    )
        .into_response())
}

#[derive(Debug, Deserialize, Validate)]
pub struct CliTokenRequest {
    /// The CLI's User-Agent string, passed through the browser round-trip.
    #[validate(length(max = 512, message = "CLI user-agent too long"))]
    #[validate(custom(function = "validate_cli_user_agent"))]
    pub client_ua: Option<String>,
    /// Native callback delivery requires a caller-held S256 verifier.
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<String>,
}

#[derive(Serialize)]
pub struct CliTokenResponse {
    pub access_token: String,
    pub refresh_token: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;

    #[test]
    fn email_domain_extracts_lowercased_host_portion() {
        assert_eq!(
            extract_email_domain("Alice@Example.COM"),
            Some("example.com".into())
        );
        assert_eq!(extract_email_domain(""), None);
        assert_eq!(extract_email_domain("no-at-sign"), None);
        // Empty domain portion (`alice@`) must not produce an empty
        // string in telemetry — egress would still send `""` as a value.
        assert_eq!(extract_email_domain("alice@"), None);
    }

    #[test]
    fn referrer_domain_strips_scheme_path_and_port() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::REFERER,
            "https://example.com:443/path?leak=secret".parse().unwrap(),
        );
        assert_eq!(
            extract_referrer_domain(&headers),
            Some("example.com".into())
        );

        // Bare hostname (rare but allowed by RFC).
        let mut h2 = HeaderMap::new();
        h2.insert(header::REFERER, "twitter.com".parse().unwrap());
        assert_eq!(extract_referrer_domain(&h2), Some("twitter.com".into()));

        // Missing header → None (signup did not arrive from web).
        let empty = HeaderMap::new();
        assert_eq!(extract_referrer_domain(&empty), None);
    }

    #[test]
    fn explicit_mobile_client_uses_token_mode() {
        let headers = HeaderMap::new();
        assert_eq!(
            resolve_auth_client_mode(&headers, Some("mobile")),
            AuthClientMode::TokenClient
        );
    }

    #[test]
    fn explicit_cli_client_preserves_token_mode_with_injected_browser_headers() {
        for client in ["cli", "CLI", " Cli "] {
            for name in [header::ORIGIN, header::REFERER] {
                let mut headers = HeaderMap::new();
                headers.insert(name, "https://app.example.com".parse().unwrap());
                assert_eq!(
                    resolve_auth_client_mode(&headers, Some(client)),
                    AuthClientMode::TokenClient
                );
            }
        }
    }

    #[test]
    fn browser_headers_default_to_session_mode() {
        let mut headers = HeaderMap::new();
        headers.insert(header::ORIGIN, "https://app.example.com".parse().unwrap());

        assert_eq!(
            resolve_auth_client_mode(&headers, None),
            AuthClientMode::BrowserSession
        );
    }

    #[test]
    fn non_browser_requests_default_to_token_mode() {
        let headers = HeaderMap::new();
        assert_eq!(
            resolve_auth_client_mode(&headers, None),
            AuthClientMode::TokenClient
        );
    }

    #[test]
    fn explicit_token_client_overrides_browser_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(header::ORIGIN, "https://app.example.com".parse().unwrap());

        assert_eq!(
            resolve_auth_client_mode(&headers, Some("token")),
            AuthClientMode::TokenClient
        );
    }

    #[test]
    fn cli_session_prefers_client_user_agent_over_browser_header() {
        let mut headers = HeaderMap::new();
        headers.insert(header::USER_AGENT, "Mozilla/5.0".parse().unwrap());

        assert_eq!(
            resolve_cli_session_user_agent(Some("nyxid-cli/0.1.0".to_string()), &headers),
            Some("nyxid-cli/0.1.0".to_string())
        );
    }

    #[test]
    fn cli_session_falls_back_to_browser_header_when_client_user_agent_is_blank() {
        let mut headers = HeaderMap::new();
        headers.insert(header::USER_AGENT, "Mozilla/5.0".parse().unwrap());

        assert_eq!(
            resolve_cli_session_user_agent(Some("   ".to_string()), &headers),
            Some("Mozilla/5.0".to_string())
        );
    }

    #[test]
    fn cli_session_falls_back_to_browser_header_when_client_user_agent_is_missing() {
        let mut headers = HeaderMap::new();
        headers.insert(header::USER_AGENT, "Mozilla/5.0".parse().unwrap());

        assert_eq!(
            resolve_cli_session_user_agent(None, &headers),
            Some("Mozilla/5.0".to_string())
        );
    }

    #[test]
    fn cli_token_request_rejects_overlong_client_user_agent() {
        let body = CliTokenRequest {
            client_ua: Some("x".repeat(513)),
            code_challenge: None,
            code_challenge_method: None,
        };

        assert!(body.validate().is_err());
    }

    #[test]
    fn cli_token_request_rejects_control_characters() {
        let body = CliTokenRequest {
            client_ua: Some("nyxid-cli/0.1.0\nspoof".to_string()),
            code_challenge: None,
            code_challenge_method: None,
        };

        assert!(body.validate().is_err());
    }

    #[test]
    fn parse_cli_token_request_body_accepts_empty_body() {
        assert!(
            parse_cli_token_request_body(Bytes::new())
                .expect("empty body should be accepted")
                .is_none()
        );
    }

    #[test]
    fn parse_cli_token_request_body_rejects_invalid_json() {
        let error = parse_cli_token_request_body(Bytes::from_static(b"{"))
            .expect_err("invalid JSON should be rejected");

        assert!(matches!(error, AppError::BadRequest(_)));
    }

    #[test]
    fn build_cookie_includes_all_attributes() {
        let c = build_cookie("name", "val", 3600, "/", true, Some(".example.com"));
        assert!(c.contains("name=val"));
        assert!(c.contains("HttpOnly"));
        assert!(c.contains("SameSite=Lax"));
        assert!(c.contains("Max-Age=3600"));
        assert!(c.contains("; Secure"));
        assert!(c.contains("Domain=.example.com"));
    }

    #[test]
    fn app_entry_hint_is_readable_host_only_and_tracks_session_lifetime() {
        let cookie = app_entry_hint_cookie(true, false);
        assert!(cookie.starts_with("__Host-nyx_app_hint=1;"));
        assert!(cookie.contains("; Secure"));
        assert!(cookie.contains("; Path=/"));
        assert!(cookie.contains(&format!("Max-Age={}", token_service::SESSION_TTL_SECS)));
        assert!(!cookie.contains("HttpOnly"));
        assert!(!cookie.contains("Domain="));
        assert!(app_entry_hint_cookie(true, true).contains("Max-Age=0"));
        assert!(app_entry_hint_cookie(false, false).starts_with("nyxid_app_hint=1;"));
    }

    #[test]
    fn build_cookie_no_secure_for_http() {
        let c = build_cookie("n", "v", 60, "/", false, None);
        assert!(!c.contains("; Secure"));
        assert!(!c.contains("Domain="));
    }

    #[test]
    fn clear_cookie_sets_max_age_zero() {
        let c = clear_cookie("tok", "/", true, None);
        assert!(c.contains("Max-Age=0"));
        assert!(c.contains("tok=;"));
    }

    #[test]
    fn resolve_auth_client_mode_web_explicit() {
        assert_eq!(
            resolve_auth_client_mode(&HeaderMap::new(), Some("web")),
            AuthClientMode::BrowserSession
        );
        assert_eq!(
            resolve_auth_client_mode(&HeaderMap::new(), Some("WEB")),
            AuthClientMode::BrowserSession
        );
    }

    #[test]
    fn resolve_auth_client_mode_empty_and_whitespace_ignored() {
        assert_eq!(
            resolve_auth_client_mode(&HeaderMap::new(), Some("")),
            AuthClientMode::TokenClient
        );
        assert_eq!(
            resolve_auth_client_mode(&HeaderMap::new(), Some("  ")),
            AuthClientMode::TokenClient
        );
    }

    #[test]
    fn parse_cli_token_request_body_valid_json() {
        let body = Bytes::from(r#"{"client_ua":"nyxid/1.0"}"#);
        let result = parse_cli_token_request_body(body).unwrap().unwrap();
        assert_eq!(result.client_ua, Some("nyxid/1.0".to_string()));
    }

    #[test]
    fn build_cookie_with_same_site_none() {
        let c = build_cookie_with_same_site("tok", "abc", 900, "/api", true, None, "None");
        assert!(c.contains("SameSite=None"));
        assert!(c.contains("; Secure"));
        assert!(c.contains("Path=/api"));
    }

    #[test]
    fn clear_cookie_with_same_site_includes_domain() {
        let c = clear_cookie_with_same_site("tok", "/", true, Some(".example.com"), "None");
        assert!(c.contains("Max-Age=0"));
        assert!(c.contains("SameSite=None"));
        assert!(c.contains("Domain=.example.com"));
    }

    #[test]
    fn extract_user_agent_returns_value() {
        let mut h = HeaderMap::new();
        h.insert(header::USER_AGENT, "nyxid-cli/0.5.0".parse().unwrap());
        assert_eq!(extract_user_agent(&h), Some("nyxid-cli/0.5.0".to_string()));
    }

    #[test]
    fn extract_user_agent_missing_returns_none() {
        assert!(extract_user_agent(&HeaderMap::new()).is_none());
    }

    #[test]
    fn looks_like_browser_request_with_sec_fetch() {
        let mut h = HeaderMap::new();
        h.insert("sec-fetch-site", "same-origin".parse().unwrap());
        assert!(looks_like_browser_request(&h));
    }

    #[test]
    fn looks_like_browser_request_empty_headers() {
        assert!(!looks_like_browser_request(&HeaderMap::new()));
    }

    #[test]
    fn validate_cli_user_agent_rejects_control_chars() {
        assert!(validate_cli_user_agent("ok\x00bad").is_err());
        assert!(validate_cli_user_agent("ok\ttab").is_err());
    }

    #[test]
    fn validate_cli_user_agent_accepts_normal_string() {
        assert!(validate_cli_user_agent("nyxid-cli/0.5.0 (macOS)").is_ok());
    }

    #[test]
    fn referrer_domain_scheme_relative() {
        let mut h = HeaderMap::new();
        h.insert(header::REFERER, "//cdn.example.com/path".parse().unwrap());
        assert_eq!(extract_referrer_domain(&h), Some("cdn.example.com".into()));
    }

    #[test]
    fn referrer_domain_with_userinfo() {
        let mut h = HeaderMap::new();
        h.insert(
            header::REFERER,
            "https://user@host.com/path".parse().unwrap(),
        );
        assert_eq!(extract_referrer_domain(&h), Some("host.com".into()));
    }

    #[test]
    fn email_domain_with_plus_addressing() {
        assert_eq!(
            extract_email_domain("user+tag@gmail.com"),
            Some("gmail.com".into())
        );
    }

    #[test]
    fn email_domain_multiple_at_signs() {
        assert_eq!(
            extract_email_domain("tricky@sign@domain.com"),
            Some("domain.com".into())
        );
    }
}

crate::errors::redacted_debug!(
    RegisterRequest,
    LoginRequest,
    LoginResponse,
    RefreshResponse,
    RefreshRequest,
    VerifyEmailRequest,
    ResetPasswordRequest,
    ChangePasswordRequest,
    SetupRequest,
    CliTokenResponse
);

#[cfg(test)]
#[test]
fn auth_dto_debug_never_discloses_credentials_but_wire_format_is_preserved() {
    let secret = "distinctive-auth-plaintext-a947";
    let login: LoginRequest = serde_json::from_value(serde_json::json!({
        "email":"user@example.test","password":secret,"mfa_code":secret,"client":"web"
    }))
    .unwrap();
    let register: RegisterRequest = serde_json::from_value(serde_json::json!({
        "email":"user@example.test","password":secret,"invite_code":secret
    }))
    .unwrap();
    let reset: ResetPasswordRequest =
        serde_json::from_value(serde_json::json!({"token":secret,"new_password":secret})).unwrap();
    let response = LoginResponse {
        user_id: "user".into(),
        access_token: Some(secret.into()),
        refresh_token: Some(secret.into()),
        expires_in: Some(900),
    };
    for value in [&login as &dyn std::fmt::Debug, &register, &reset, &response] {
        assert!(!format!("{value:?}").contains(secret));
    }
    assert_eq!(
        serde_json::to_value(response).unwrap()["access_token"],
        secret
    );
}

#[cfg(test)]
mod setup_tests;
