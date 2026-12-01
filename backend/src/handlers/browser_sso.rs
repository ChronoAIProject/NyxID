use std::net::SocketAddr;

use axum::{
    Json,
    extract::{ConnectInfo, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use zeroize::Zeroizing;

use crate::{
    AppState,
    crypto::token::generate_random_token,
    errors::AppResult,
    services::{browser_sso_provider as provider, browser_sso_rp as rp, token_service},
};

use super::auth::{append_set_cookie, apply_browser_session_cookies, build_cookie, clear_cookie};

const BINDING_COOKIE: &str = "__Host-nyx_browser_sso";

#[derive(Deserialize)]
pub struct StartQuery {
    return_to: Option<String>,
}

pub async fn start(
    State(state): State<AppState>,
    Query(query): Query<StartQuery>,
) -> AppResult<Response> {
    if state.config.browser_sso.upstream.is_none() {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    let (url, binding) = rp::start(&state, query.return_to.as_deref()).await?;
    let mut response = Redirect::to(url.as_str()).into_response();
    append_set_cookie(
        response.headers_mut(),
        build_cookie(
            BINDING_COOKIE,
            &binding,
            rp::TRANSACTION_TTL,
            "/",
            true,
            None,
        ),
    )?;
    Ok(response)
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    state: String,
    code: Option<String>,
    error: Option<String>,
}

fn browser_binding(headers: &HeaderMap) -> Option<&str> {
    crate::mw::browser_cookies::unique_cookie(headers, BINDING_COOKIE)
        .filter(|value| value.len() == 64)
}

pub async fn callback(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    query: Result<Query<CallbackQuery>, axum::extract::rejection::QueryRejection>,
) -> AppResult<Response> {
    if state.config.browser_sso.upstream.is_none() {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    let (Ok(Query(query)), Some(binding)) = (query, browser_binding(&headers)) else {
        return invalid_callback();
    };
    if query.state.len() != 64 {
        return invalid_callback();
    }
    let txn = match rp::consume(&state, &query.state, binding).await {
        Ok(txn) => txn,
        Err(error) => {
            tracing::info!(
                reason = error.error_key(),
                "Browser SSO transaction rejected"
            );
            return invalid_callback();
        }
    };
    let result = match query.code.as_deref() {
        Some(code) if code.len() == 64 && query.error.is_none() => {
            finish(&state, peer, &headers, &txn, code).await
        }
        _ => Err(provider::denied()),
    };
    let mut response = match result {
        Ok(response) => response,
        Err(error) => {
            tracing::info!(reason = error.error_key(), "Browser SSO sign-in rejected");
            let message = if matches!(error, crate::errors::AppError::OAuthAuthorityUnavailable) {
                "/login?browser_sso_error=unavailable"
            } else {
                "/login?browser_sso_error=denied"
            };
            Redirect::to(message).into_response()
        }
    };
    append_set_cookie(
        response.headers_mut(),
        clear_cookie(BINDING_COOKIE, "/", true, None),
    )?;
    Ok(response)
}

fn invalid_callback() -> AppResult<Response> {
    let mut response = Redirect::to("/login?browser_sso_error=invalid").into_response();
    append_set_cookie(
        response.headers_mut(),
        clear_cookie(BINDING_COOKIE, "/", true, None),
    )?;
    Ok(response)
}

async fn finish(
    state: &AppState,
    peer: SocketAddr,
    headers: &HeaderMap,
    row: &rp::LoginTransaction,
    code: &str,
) -> AppResult<Response> {
    let (user, binding) = rp::exchange(state, row, code).await?;
    // Discovery, code exchange and key retrieval happen once, outside retry.
    // Only definite local DB aborts can replay local session/MFA issuance.
    let ip = crate::mw::rate_limit::AuditIp::resolve(
        headers,
        Some(peer),
        &state.config.trusted_proxy_ips,
    )
    .0;
    let agent = super::auth::extract_user_agent(headers);
    let response = crate::services::transaction_service::run_db_only(
        &state.db,
        &(state, &user, &binding, row, ip, agent),
        |transaction, context| {
            Box::pin(async move {
                let (state, user, binding, row, ip, agent) = context;
                if user.mfa_enabled {
                    rp::fence_local_admission(&state.db, transaction, &user.id, true, binding)
                        .await?;
                    let secret = Zeroizing::new(generate_random_token());
                    let pending = token_service::insert_mfa_pending_session_with_method(
                        &state.db,
                        &user.id,
                        &token_service::mfa_challenge_hash(&secret, true),
                        Some(rp::METHOD),
                        Some(&mut *transaction),
                    )
                    .await?;
                    rp::attach_binding(
                        &state.db,
                        crate::models::session::MFA_CHALLENGES,
                        &pending,
                        binding,
                        transaction,
                    )
                    .await?;
                    let destination = format!(
                        "/login?mfa=required&return_to={}",
                        urlencoding::encode(&row.destination)
                    );
                    let mut response = Redirect::to(&destination).into_response();
                    append_set_cookie(
                        response.headers_mut(),
                        super::mfa::mfa_challenge_cookie(&secret, true, None),
                    )?;
                    return Ok(response);
                }
                let session = rp::create_session(
                    state,
                    &user.id,
                    ip.as_deref(),
                    agent.as_deref(),
                    transaction,
                    false,
                    binding,
                )
                .await?;
                let mut response = Redirect::to(&row.destination).into_response();
                apply_browser_session_cookies(
                    response.headers_mut(),
                    &session.session_token,
                    true,
                    None,
                )?;
                Ok(response)
            })
        },
    )
    .await?;
    tracing::info!(
        mfa_required = user.mfa_enabled,
        "Browser SSO first factor accepted"
    );
    Ok(response)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusRequest {
    client_id: String,
    client_secret: Zeroizing<String>,
    grant: Zeroizing<String>,
}

pub async fn status(
    State(state): State<AppState>,
    axum::Form(body): axum::Form<StatusRequest>,
) -> Response {
    let response =
        match provider::status(&state, &body.client_id, &body.client_secret, &body.grant).await {
            Ok(active) => Json(serde_json::json!({"active": active})).into_response(),
            Err(error) => error.into_response(),
        };
    crate::mw::browser_cookies::private_response(response)
}

#[cfg(test)]
mod cookie_cleanup_tests {
    use super::*;

    #[tokio::test]
    async fn invalid_browser_sso_callbacks_clear_even_malformed_or_duplicate_bindings() {
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.browser_sso.upstream = Some(crate::config::browser_sso::Upstream {
            issuer: "https://issuer.example".into(),
            browser_origin: url::Url::parse("https://issuer.example").unwrap(),
            client_id: uuid::Uuid::new_v4().to_string(),
            client_secret: Zeroizing::new("secret".into()),
            status_max_age_secs: 300,
            http: reqwest::Client::new(),
        });
        for cookie in [
            "",
            "__Host-nyx_browser_sso=malformed",
            "__Host-nyx_browser_sso=one; __Host-nyx_browser_sso=two",
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(axum::http::header::COOKIE, cookie.parse().unwrap());
            let response = callback(
                State(state.clone()),
                ConnectInfo("127.0.0.1:1234".parse().unwrap()),
                headers,
                Ok(Query(CallbackQuery {
                    state: "invalid".into(),
                    code: None,
                    error: None,
                })),
            )
            .await
            .unwrap();
            assert_eq!(
                response.headers()[axum::http::header::LOCATION],
                "/login?browser_sso_error=invalid"
            );
            let cookie = response.headers()[axum::http::header::SET_COOKIE]
                .to_str()
                .unwrap();
            assert!(cookie.starts_with("__Host-nyx_browser_sso=;") && cookie.contains("Max-Age=0"));
        }
    }
}
