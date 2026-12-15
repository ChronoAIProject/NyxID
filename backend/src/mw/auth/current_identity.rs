use axum::{
    extract::FromRequestParts,
    http::{HeaderMap, Method, header, request::Parts},
};

use super::{
    AuthMethod, AuthUser, ProfileAccount, SESSION_COOKIE_NAME, is_api_key_request, parse_cookie,
};
use crate::{
    AppState,
    errors::{AppError, AppResult, access_denial::CredentialType},
};

pub(crate) enum CurrentIdentity {
    Human(Box<ProfileAccount>),
    AgentKey(Box<AuthUser>),
}

fn identity_view(parts: &Parts) -> bool {
    let mut views = url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
        .filter(|(name, _)| name == "view");
    parts.method == Method::GET
        && views.next().is_some_and(|(_, value)| value == "identity")
        && views.next().is_none()
}

fn has_single_agent_key_transport(headers: &HeaderMap, isolated_cookies: bool) -> bool {
    let session_cookie = if isolated_cookies {
        crate::mw::browser_cookies::SESSION_COOKIE
    } else {
        SESSION_COOKIE_NAME
    };
    let credential_headers = headers.get_all(header::AUTHORIZATION).iter().count()
        + headers.get_all("x-api-key").iter().count();
    credential_headers == 1
        && !headers.get_all(header::COOKIE).iter().any(|value| {
            value
                .to_str()
                .ok()
                .and_then(|value| parse_cookie(value, session_cookie))
                .is_some()
        })
}

fn refuse_api_key() -> AppError {
    AppError::unsupported_credential(
        "API keys cannot access this endpoint",
        CredentialType::ApiKey,
    )
}

impl FromRequestParts<AppState> for CurrentIdentity {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> AppResult<Self> {
        let identity_view = identity_view(parts);
        if !identity_view && is_api_key_request(&parts.headers) {
            return Err(refuse_api_key());
        }
        let mut account = None;
        let auth = AuthUser::authenticate(parts, state, Some(&mut account)).await?;
        let unsupported = match auth.auth_method {
            AuthMethod::Session | AuthMethod::AccessToken | AuthMethod::Delegated => {
                if parts.headers.contains_key("x-api-key") {
                    return Err(refuse_api_key());
                }
                let account = match account {
                    Some(user) => ProfileAccount(user),
                    None => ProfileAccount::load(state, &auth).await?,
                };
                return Ok(Self::Human(Box::new(account)));
            }
            AuthMethod::ApiKey => {
                if !identity_view
                    || !has_single_agent_key_transport(
                        &parts.headers,
                        state.config.browser_sso.isolated_cookies,
                    )
                {
                    return Err(refuse_api_key());
                }
                return Ok(Self::AgentKey(Box::new(auth)));
            }
            AuthMethod::Relay => CredentialType::Relay,
            AuthMethod::ServiceAccount => CredentialType::ServiceAccount,
        };
        Err(AppError::unsupported_credential(
            "This credential cannot access the current identity endpoint",
            unsupported,
        ))
    }
}
