use super::{
    auth::{apply_browser_session_cookies, build_cookie, extract_user_agent},
    login_client_context::resolve_client_ip,
};

#[cfg(test)]
mod tests;
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        login_approval::{LoginApproval, LoginFlow},
        user::User,
    },
    services::{
        api_key_validation, audit_service, auth_agent_key_login_service as agent,
        auth_device_service as device, auth_service, catalog_service,
        login_approval_service as service, mfa_service,
    },
};
use axum::{
    Json,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode, header},
};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use validator::Validate;

type Private<T> = (HeaderMap, Json<T>);
fn private<T>(body: T) -> Private<T> {
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    (headers, Json(body))
}
fn cookie_name(id: &str) -> String {
    format!("nyx_approval_{}", id.replace('-', ""))
}
fn origin(state: &AppState, headers: &HeaderMap) -> AppResult<()> {
    if !headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|origin| state.config.frontend_origin_allowed(origin))
    {
        return Err(AppError::Forbidden(
            "Request verification must start from NyxID.".into(),
        ));
    }
    Ok(())
}
async fn limit(
    state: &AppState,
    headers: &HeaderMap,
    addr: SocketAddr,
    actor: Option<&str>,
) -> AppResult<String> {
    let ip = resolve_client_ip(headers, addr, state)?;
    if !state.auth_device_approve_limiter.check_shared(ip).await? {
        return Err(AppError::AuthDeviceCodeRateLimited);
    }
    if let Some(actor) = actor
        && !state
            .auth_device_approve_per_user_limiter
            .check_shared(&format!("user:{actor}"))
            .await?
    {
        return Err(AppError::AuthDeviceCodeRateLimited);
    }
    Ok(ip.to_string())
}
pub(super) async fn load(
    state: &AppState,
    headers: &HeaderMap,
    id: &str,
) -> AppResult<LoginApproval> {
    uuid::Uuid::parse_str(id).map_err(|_| service::invalid())?;
    let name = cookie_name(id);
    let name = if state.config.browser_sso.isolated_cookies {
        format!("__Host-{name}")
    } else {
        name
    };
    let secret =
        crate::mw::browser_cookies::unique_cookie(headers, &name).ok_or_else(service::invalid)?;
    service::load(&state.db, state.auth_device_hmac_key.as_slice(), id, secret).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BeginBody {
    flow: LoginFlow,
    user_code: String,
    keep_signed_in: bool,
}
#[derive(Serialize)]
pub struct Identity {
    id: String,
    email: String,
    display_name: Option<String>,
}
#[derive(Serialize)]
pub struct ApprovalStatus {
    id: String,
    flow: LoginFlow,
    user_code: String,
    verified: bool,
    mfa_required: bool,
    keep_signed_in: bool,
    expires_at: String,
    user: Option<Identity>,
}
async fn response(state: &AppState, row: &LoginApproval) -> AppResult<ApprovalStatus> {
    let user = if row.verified {
        Some(service::user(&state.db, row).await?)
    } else {
        None
    };
    status_response(row, user.as_ref())
}

fn status_response(row: &LoginApproval, user: Option<&User>) -> AppResult<ApprovalStatus> {
    Ok(ApprovalStatus {
        id: row.id.clone(),
        flow: row.flow,
        user_code: row.user_code.clone(),
        verified: row.verified,
        mfa_required: row.user_id.is_some() && !row.verified,
        keep_signed_in: row.keep_signed_in,
        expires_at: row.expires_at.to_rfc3339(),
        user: user.map(|u| Identity {
            id: u.id.clone(),
            email: u.email.clone(),
            display_name: u.display_name.clone(),
        }),
    })
}
pub async fn begin(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<BeginBody>,
) -> AppResult<Private<ApprovalStatus>> {
    origin(&state, &headers)?;
    limit(&state, &headers, addr, None).await?;
    let (row, secret) = service::begin(
        &state.db,
        state.auth_device_hmac_key.as_slice(),
        body.flow,
        &body.user_code,
        body.keep_signed_in,
    )
    .await?;
    let (mut headers, body) = private(response(&state, &row).await?);
    headers.append(
        header::SET_COOKIE,
        build_cookie(
            &cookie_name(&row.id),
            &secret,
            (row.expires_at - chrono::Utc::now()).num_seconds().max(1),
            "/api/v1/auth",
            state.config.use_secure_cookies(),
            None,
        )
        .parse()
        .map_err(|_| service::invalid())?,
    );
    Ok((headers, body))
}
pub async fn status(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> AppResult<Private<ApprovalStatus>> {
    let row = load(&state, &headers, &id).await?;
    Ok(private(response(&state, &row).await?))
}

async fn complete(
    state: &AppState,
    row: &LoginApproval,
    mfa: bool,
    headers: &HeaderMap,
    addr: SocketAddr,
) -> AppResult<Private<ApprovalStatus>> {
    let method = if mfa { "password_mfa" } else { "password" };
    complete_identity(
        state,
        row,
        IdentityCompletion {
            trusted_authentication: mfa,
            method,
            app_request: None,
            completion: None,
        },
        headers,
        addr,
    )
    .await
}

struct IdentityCompletion<'a> {
    trusted_authentication: bool,
    method: &'a str,
    app_request: Option<&'a crate::models::auth_device_code::AuthDeviceCode>,
    completion: Option<mfa_service::LoginCompletion>,
}
async fn complete_identity(
    state: &AppState,
    row: &LoginApproval,
    identity: IdentityCompletion<'_>,
    headers: &HeaderMap,
    addr: SocketAddr,
) -> AppResult<Private<ApprovalStatus>> {
    let IdentityCompletion {
        trusted_authentication,
        method,
        app_request,
        mut completion,
    } = identity;
    let prepared: AppResult<_> = async {
        service::live(&state.db, state.auth_device_hmac_key.as_slice(), row).await?;
        let actor = service::user(&state.db, row).await?;
        let ip = resolve_client_ip(headers, addr, state)?.to_string();
        Ok((actor, ip))
    }
    .await;
    let (actor, ip) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            if let Some(completion) = completion.take() {
                completion.abort().await?;
            }
            return Err(error);
        }
    };
    if actor.mfa_enabled
        && !trusted_authentication
        && app_request
            .and_then(|r| r.mfa_policy_revision.as_ref())
            .is_none()
    {
        if let Some(completion) = completion.take() {
            completion.abort().await?;
        }
        return Ok(private(response(state, row).await?));
    }
    let ua = extract_user_agent(headers);
    let mut ordinary_transaction = if completion.is_none() {
        let mut transaction = state.db.client().start_session().await?;
        transaction
            .start_transaction()
            .write_concern(mongodb::options::WriteConcern::majority())
            .await?;
        Some(transaction)
    } else {
        None
    };
    let transaction = completion
        .as_mut()
        .map(|completion| &mut completion.transaction)
        .or(ordinary_transaction.as_mut())
        .expect("completion transaction");
    let prepared: AppResult<_> = async {
        let (verified, session) = service::verify_identity_in_transaction(
            &state.db,
            row,
            trusted_authentication,
            &ip,
            ua.as_deref(),
            app_request,
            state.config.browser_sso.isolated_cookies,
            transaction,
        )
        .await?;
        // The already-verified actor snapshot supplies identity display data;
        // no fallible database reads or header construction follow proof commit.
        let (mut headers, body) = private(status_response(&verified, Some(&actor))?);
        if let Some(session) = session {
            apply_browser_session_cookies(
                &mut headers,
                &session.session_token,
                state.config.use_secure_cookies(),
                state.config.cookie_domain(),
            )?;
        }
        Ok((verified, headers, body))
    }
    .await;
    let (row, result_headers, body) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            if let Some(completion) = completion {
                completion.abort().await?;
            }
            if let Some(mut transaction) = ordinary_transaction {
                transaction.abort_transaction().await?;
            }
            if matches!(error, AppError::AuthDeviceCodeDenied)
                && let Some(request) = app_request
                && let Some(revision) = request.mfa_policy_revision.as_deref()
            {
                crate::services::approved_sign_in_policy::deny_undelivered(
                    &state.db,
                    crate::models::auth_device_code::COLLECTION_NAME,
                    &request.id,
                    revision,
                )
                .await?;
            }
            return Err(error);
        }
    };
    if let Some(completion) = completion {
        let factor = completion.commit().await?;
        mfa_service::notify_recovery_use(state, &actor.id, factor);
    }
    if let Some(mut transaction) = ordinary_transaction {
        crate::services::transaction_service::commit(&mut transaction).await?;
    }
    if row.keep_signed_in {
        crate::services::billing::schedules::eligibility::after_human_login(&state.db, &actor.id)
            .await;
    }
    audit_service::log_async(
        state.db.clone(),
        Some(actor.id),
        "login_request_identity_verified".into(),
        Some(
            serde_json::json!({"request_id": row.request_id, "keep_signed_in": row.keep_signed_in,
                "method": method, "mfa_verified": row.mfa_verified, "mfa_policy": row.mfa_policy_revision.as_ref().map(|_| "approved_sign_in"),
                "policy_default": row.mfa_policy_revision.as_deref() == Some(crate::services::approved_sign_in_policy::DEFAULT_REVISION)}),
        ),
        Some(ip),
        ua,
        None,
        None,
    );
    Ok((result_headers, body))
}

pub async fn app_request(
    State(state): State<AppState>,
    Path(id): Path<String>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<super::auth_device::AuthDeviceRequestBody>,
) -> AppResult<Private<super::auth_device::AuthDeviceRequestResponse>> {
    origin(&state, &headers)?;
    let row = load(&state, &headers, &id).await?;
    limit(&state, &headers, addr, None).await?;
    let context =
        super::login_client_context::capture_client_context(&headers, addr, &state, body)?;
    let request = service::begin_app(
        &state.db,
        state.auth_device_hmac_key.as_slice(),
        &row,
        context,
    )
    .await?;
    let mut url = url::Url::parse(&state.config.frontend_url).map_err(|_| service::invalid())?;
    url.set_path("/login/device");
    url.set_query(None);
    let verification_uri = url.to_string();
    url.query_pairs_mut()
        .append_pair("user_code", &request.user_code);
    Ok(private(super::auth_device::AuthDeviceRequestResponse {
        app_verification_uri: super::mobile_app_links::app_verification_uri(
            &state.config,
            &request.user_code,
        ),
        device_code: request.device_code,
        user_code: request.user_code,
        verification_uri,
        verification_uri_complete: url.to_string(),
        expires_in: request.expires_in,
        interval: request.interval,
    }))
}

pub async fn app_poll(
    State(state): State<AppState>,
    Path(id): Path<String>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<super::auth_device::AuthDevicePollBody>,
) -> AppResult<Private<ApprovalStatus>> {
    origin(&state, &headers)?;
    let row = load(&state, &headers, &id).await?;
    let ip = resolve_client_ip(&headers, addr, &state)?;
    if !state.auth_device_poll_limiter.check_shared(ip).await? {
        return Err(AppError::AuthDeviceCodeRateLimited);
    }
    let (row, request) = service::app_identity(
        &state.db,
        state.auth_device_hmac_key.as_slice(),
        &row,
        &body.device_code,
    )
    .await?;
    complete_identity(
        &state,
        &row,
        IdentityCompletion {
            trusted_authentication: request.mfa_assured,
            method: "app",
            app_request: Some(&request),
            completion: None,
        },
        &headers,
        addr,
    )
    .await
}
pub async fn password(
    State(state): State<AppState>,
    Path(id): Path<String>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<super::auth::LoginRequest>,
) -> AppResult<Private<ApprovalStatus>> {
    origin(&state, &headers)?;
    let row = load(&state, &headers, &id).await?;
    limit(&state, &headers, addr, None).await?;
    service::attempt(&state.db, &row).await?;
    body.validate()
        .map_err(|e| AppError::ValidationError(e.to_string()))?;
    let actor = auth_service::authenticate_user(&state.db, &body.email, &body.password).await?;
    finish_password_identity(&state, &row, &actor, &headers, addr).await
}
pub(crate) async fn finish_password_identity(
    state: &AppState,
    row: &LoginApproval,
    actor: &User,
    headers: &HeaderMap,
    addr: SocketAddr,
) -> AppResult<Private<ApprovalStatus>> {
    let row = service::identify_password(&state.db, row, actor).await?;
    complete(state, &row, false, headers, addr).await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MfaBody {
    code: String,
}
pub async fn mfa(
    State(state): State<AppState>,
    Path(id): Path<String>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<MfaBody>,
) -> AppResult<Private<ApprovalStatus>> {
    origin(&state, &headers)?;
    let row = load(&state, &headers, &id).await?;
    let actor = service::user(&state.db, &row).await?;
    limit(&state, &headers, addr, Some(&actor.id)).await?;
    service::attempt(&state.db, &row).await?;
    let factor = mfa_service::begin_login_completion(
        &state.db,
        &state.encryption_keys,
        &actor.id,
        &body.code,
        None,
    )
    .await?
    .ok_or_else(|| AppError::AuthenticationFailed("Invalid MFA code".into()))?;
    complete_identity(
        &state,
        &row,
        IdentityCompletion {
            trusted_authentication: true,
            method: "password_mfa",
            app_request: None,
            completion: Some(factor),
        },
        &headers,
        addr,
    )
    .await
}

#[derive(Serialize)]
pub struct Inventory {
    options: agent::LoginOptions,
    catalog: super::catalog::CatalogListResponse,
}
pub async fn inventory(
    State(state): State<AppState>,
    Path(id): Path<String>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> AppResult<Private<Inventory>> {
    let row = load(&state, &headers, &id).await?;
    if !row.verified {
        return Err(service::invalid());
    }
    let actor = service::user(&state.db, &row).await?;
    limit(&state, &headers, addr, Some(&actor.id)).await?;
    let options = match row.flow {
        LoginFlow::Device => {
            device::options(
                &state.db,
                state.auth_device_hmac_key.as_slice(),
                &actor.id,
                &row.user_code,
            )
            .await?
        }
        LoginFlow::AgentKey => {
            agent::options(
                &state.db,
                state.auth_device_hmac_key.as_slice(),
                &actor.id,
                &row.user_code,
            )
            .await?
        }
    };
    let entries = catalog_service::list_catalog_all(&state.db, &state.encryption_keys, &actor.id)
        .await?
        .into_iter()
        .map(|e| super::catalog::catalog_entry_response(&state.config, e))
        .collect();
    service::live(&state.db, state.auth_device_hmac_key.as_slice(), &row).await?;
    Ok(private(Inventory {
        options,
        catalog: super::catalog::CatalogListResponse {
            entries,
            next_cursor: None,
        },
    }))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionBody {
    selection: Option<agent::Selection>,
    credential_expires_at: Option<String>,
}
#[derive(Serialize)]
pub struct Decision {
    ok: bool,
}
pub async fn approve(
    State(state): State<AppState>,
    Path(id): Path<String>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<DecisionBody>,
) -> AppResult<Private<Decision>> {
    origin(&state, &headers)?;
    let row = load(&state, &headers, &id).await?;
    if !row.verified {
        return Err(service::invalid());
    }
    let actor = service::user(&state.db, &row).await?;
    let mut authority = crate::services::session_authority::DerivedMfaAuthority::new(
        actor.mfa_enabled,
        row.mfa_verified,
    );
    authority.app_policy_revision = row
        .mfa_policy_revision
        .as_deref()
        .map(uuid::Uuid::parse_str)
        .transpose()
        .map_err(|_| service::invalid())?;
    let ip = limit(&state, &headers, addr, Some(&actor.id)).await?;
    let ua = extract_user_agent(&headers);
    let expiry = body
        .credential_expires_at
        .as_deref()
        .map(api_key_validation::parse_expires_at)
        .transpose()?;
    if body.selection.is_none() && (row.flow == LoginFlow::AgentKey || expiry.is_some()) {
        return Err(AppError::ValidationError(
            "An Agent Key selection is required.".into(),
        ));
    }
    service::close(&state.db, &row).await?;
    let result = match row.flow {
        LoginFlow::AgentKey => {
            agent::approve(
                &state.db,
                &state.encryption_keys,
                state.auth_device_hmac_key.as_slice(),
                &actor.id,
                &row.user_code,
                body.selection.unwrap(),
                expiry,
                Some(&ip),
                ua.as_deref(),
                authority,
            )
            .await
        }
        LoginFlow::Device => {
            let input = device::ApproveInput {
                user_id: actor.id,
                user_code: row.user_code.clone(),
                approver_ip: Some(ip),
                approver_user_agent: ua,
            };
            if let Some(selection) = body.selection {
                device::approve_with_agent_key(
                    &state.db,
                    &state.encryption_keys,
                    state.auth_device_hmac_key.as_slice(),
                    input,
                    selection,
                    expiry,
                    authority,
                )
                .await
            } else {
                device::approve(
                    &state.db,
                    &state.config,
                    &state.jwt_keys,
                    &state.encryption_keys,
                    state.auth_device_hmac_key.as_slice(),
                    input,
                    authority,
                )
                .await
            }
        }
    };
    if let Err(error) = result {
        service::retry_decision(&state.db, &row).await?;
        return Err(error);
    }
    let (mut headers, body) = private(Decision { ok: true });
    super::auth::append_set_cookie(
        &mut headers,
        super::auth::clear_cookie(
            &cookie_name(&id),
            "/",
            state.config.use_secure_cookies(),
            state.config.cookie_domain(),
        ),
    )?;
    Ok((headers, body))
}
pub async fn deny(
    State(state): State<AppState>,
    Path(id): Path<String>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> AppResult<Private<Decision>> {
    origin(&state, &headers)?;
    let row = load(&state, &headers, &id).await?;
    if !row.verified {
        return Err(service::invalid());
    }
    let actor = service::user(&state.db, &row).await?;
    let ip = limit(&state, &headers, addr, Some(&actor.id)).await?;
    let ua = extract_user_agent(&headers);
    service::close(&state.db, &row).await?;
    let result = match row.flow {
        LoginFlow::AgentKey => {
            agent::deny(
                &state.db,
                state.auth_device_hmac_key.as_slice(),
                &actor.id,
                &row.user_code,
                Some(&ip),
                ua.as_deref(),
            )
            .await
        }
        LoginFlow::Device => {
            device::deny(
                &state.db,
                state.auth_device_hmac_key.as_slice(),
                device::DenyInput {
                    user_id: actor.id,
                    user_code: row.user_code.clone(),
                    denier_ip: Some(ip),
                    denier_user_agent: ua,
                },
            )
            .await
        }
    };
    if let Err(error) = result {
        service::retry_decision(&state.db, &row).await?;
        return Err(error);
    }
    let (mut headers, body) = private(Decision { ok: true });
    super::auth::append_set_cookie(
        &mut headers,
        super::auth::clear_cookie(
            &cookie_name(&id),
            "/",
            state.config.use_secure_cookies(),
            state.config.cookie_domain(),
        ),
    )?;
    Ok((headers, body))
}
pub async fn cancel(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> AppResult<Private<Decision>> {
    origin(&state, &headers)?;
    let row = load(&state, &headers, &id).await?;
    service::close(&state.db, &row).await?;
    Ok(private(Decision { ok: true }))
}

pub(super) fn social_id(raw: &str) -> Option<&str> {
    raw.strip_prefix("approval:")
        .and_then(|s| s.split_once(':'))
        .map(|(id, _)| id)
}
pub(super) async fn social_complete(
    state: &AppState,
    raw: &str,
    actor: &User,
    headers: &HeaderMap,
    addr: SocketAddr,
) -> AppResult<(StatusCode, HeaderMap, ())> {
    let id = social_id(raw).ok_or_else(service::invalid)?;
    let row =
        service::consume_social(&state.db, state.auth_device_hmac_key.as_slice(), id, raw).await?;
    let row = service::identify(&state.db, &row, actor).await?;
    // Social identity proves the external first factor only. NyxID MFA users
    // still complete the approval MFA step, including request-only approvals.
    let (mut headers, _) = complete_identity(
        state,
        &row,
        IdentityCompletion {
            trusted_authentication: false,
            method: "social",
            app_request: None,
            completion: None,
        },
        headers,
        addr,
    )
    .await?;
    // Identity and scope hints remain in tab-local state. The callback carries no credential.
    let mut url = url::Url::parse(&state.config.frontend_url).map_err(|_| service::invalid())?;
    url.set_path(&format!(
        "/login/{}",
        match row.flow {
            LoginFlow::Device => "device",
            LoginFlow::AgentKey => "agent-key",
        }
    ));
    url.query_pairs_mut()
        .append_pair("user_code", &row.user_code);
    headers.insert(
        header::LOCATION,
        url.as_str().parse().map_err(|_| service::invalid())?,
    );
    Ok((StatusCode::FOUND, headers, ()))
}

#[cfg(test)]
mod domain_alias_tests {
    #[tokio::test]
    async fn domain_alias_browser_origin_gate_is_opt_in() {
        let mut state = crate::test_utils::test_app_state_no_db().await;
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("origin", "https://old.example".parse().unwrap());
        assert!(super::origin(&state, &headers).is_err());
        state.config.domain_aliases.frontend_urls = vec!["https://old.example".into()];
        assert!(super::origin(&state, &headers).is_ok());
        headers.insert("origin", "https://old.example.evil".parse().unwrap());
        assert!(super::origin(&state, &headers).is_err());
    }
}
