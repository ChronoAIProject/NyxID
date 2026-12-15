use axum::{extract::FromRequestParts, http::request::Parts};

use super::{AuthMethod, AuthUser, ProfileAccount};
use crate::{
    AppState,
    errors::{AppError, AppResult, access_denial::CredentialType},
};

pub(crate) enum CurrentIdentity {
    Human(Box<ProfileAccount>),
    AgentKey(Box<AuthUser>),
}

impl FromRequestParts<AppState> for CurrentIdentity {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> AppResult<Self> {
        let mut account = None;
        let auth = AuthUser::authenticate(parts, state, Some(&mut account)).await?;
        let unsupported = match auth.auth_method {
            AuthMethod::Session | AuthMethod::AccessToken | AuthMethod::Delegated => {
                if parts.headers.contains_key("x-api-key") {
                    return Err(AppError::unsupported_credential(
                        "API keys cannot access this endpoint",
                        CredentialType::ApiKey,
                    ));
                }
                let account = match account {
                    Some(user) => ProfileAccount(user),
                    None => ProfileAccount::load(state, &auth).await?,
                };
                return Ok(Self::Human(Box::new(account)));
            }
            AuthMethod::ApiKey => return Ok(Self::AgentKey(Box::new(auth))),
            AuthMethod::Relay => CredentialType::Relay,
            AuthMethod::ServiceAccount => CredentialType::ServiceAccount,
        };
        Err(AppError::unsupported_credential(
            "This credential cannot access the current identity endpoint",
            unsupported,
        ))
    }
}
