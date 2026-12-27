//! Wire compatibility is selected by the refresh entry, never by token contents.
use super::*;
use crate::crypto::secret_json::SecretJson;
use crate::services::{
    oauth_client_auth, provider_diagnostics, user_credentials_service::ResolvedOAuthCredentials,
};

#[derive(Clone, Copy)]
pub(crate) enum Refresh {
    ProviderToken,
    ApiKey,
}

pub(crate) enum Reply {
    Rejected { diagnostic: String, error: AppError },
    Transient,
    Tokens(Tokens),
}

pub(crate) struct Tokens {
    entry: Refresh,
    data: SecretJson,
}

impl Tokens {
    pub(crate) fn payload(&self) -> &serde_json::Value {
        match self.entry {
            Refresh::ApiKey => oauth_token_payload(&self.data.0),
            Refresh::ProviderToken => &self.data.0,
        }
    }
    pub(crate) fn access(&self) -> AppResult<&str> {
        self.payload()["access_token"]
            .as_str()
            .ok_or_else(|| AppError::Internal("Missing access_token in refresh response".into()))
    }
}

impl Refresh {
    pub(crate) fn request(
        self,
        provider: &ProviderConfig,
        resolved: &ResolvedOAuthCredentials,
        token_url: &str,
        refresh_token: &str,
    ) -> AppResult<reqwest::RequestBuilder> {
        let mut params = zeroize::Zeroizing::new(vec![
            ("grant_type".to_string(), "refresh_token".to_string()),
            ("refresh_token".to_string(), refresh_token.to_string()),
        ]);
        if matches!(self, Self::ApiKey) {
            return oauth_client_auth::token_request(provider, resolved, token_url, &params);
        }
        let method = crate::services::oauth_client_auth::ClientAuthMethod::parse(
            &provider.token_endpoint_auth_method,
        )?;
        if provider.apex_profile.is_some() {
            return Err(crate::services::apex_oauth_service::reconnect());
        }
        method.append(provider, resolved, &mut params)?;
        // Legacy refresh preserves its historic form default.
        apply_token_resource(provider, &mut params);
        let request = encode_oauth_request(
            expect_json_response(token_exchange_client().post(token_url)),
            provider,
            provider.token_request_encoding.as_deref().unwrap_or("form"),
            &params,
        )?;
        method.apply(
            provider,
            resolved,
            request,
            crate::services::oauth_client_auth::AuthPurpose::Token,
        )
    }

    pub(crate) fn interpret(self, status: reqwest::StatusCode, body: &str) -> AppResult<Reply> {
        if !status.is_success() {
            if matches!(self, Self::ApiKey)
                && (status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS)
            {
                return Ok(Reply::Transient);
            }
            return Ok(Reply::Rejected {
                diagnostic: provider_diagnostics::refresh_failure(status, body),
                error: AppError::Internal(format!("Token refresh failed with status {status}")),
            });
        }
        let data: SecretJson = serde_json::from_str(body)
            .map_err(|_| AppError::Internal("Invalid token refresh response".into()))?;
        if matches!(self, Self::ApiKey) && data.0["code"].as_i64().is_some_and(|code| code != 0) {
            let error = provider_diagnostics::rejection(&data.0).expect("nonzero provider code");
            return Ok(Reply::Rejected {
                diagnostic: format!("Refresh failed ({}): {}", error.code, error.message),
                error: AppError::Internal(
                    "Token refresh failed (provider returned non-zero code)".into(),
                ),
            });
        }
        Ok(Reply::Tokens(Tokens { entry: self, data }))
    }
}

pub(crate) async fn send(
    request: reqwest::RequestBuilder,
) -> AppResult<(reqwest::StatusCode, Zeroizing<String>)> {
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
    Ok((status, response_body))
}

pub(crate) fn oauth_token_payload(token_data: &serde_json::Value) -> &serde_json::Value {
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

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;
    #[test]
    fn status_and_payload_follow_the_store() {
        for code in [429, 503, 400] {
            let status = StatusCode::from_u16(code).unwrap();
            for entry in [Refresh::ApiKey, Refresh::ProviderToken] {
                let reply = entry
                    .interpret(status, r#"{"error":"invalid_grant"}"#)
                    .unwrap();
                if matches!(entry, Refresh::ApiKey) && code != 400 {
                    assert!(matches!(reply, Reply::Transient));
                } else {
                    assert!(matches!(reply, Reply::Rejected { .. }));
                }
            }
        }
        for entry in [Refresh::ApiKey, Refresh::ProviderToken] {
            for (body, expected) in [
                (
                    r#"{"access_token":"top","data":{"access_token":"nested"}}"#,
                    Some("top"),
                ),
                (
                    r#"{"code":0,"data":{"access_token":"nested"}}"#,
                    matches!(entry, Refresh::ApiKey).then_some("nested"),
                ),
                ("{}", None),
            ] {
                let Reply::Tokens(tokens) = entry.interpret(StatusCode::OK, body).unwrap() else {
                    panic!("unexpected rejection")
                };
                assert_eq!(tokens.access().ok(), expected);
            }
            assert_eq!(
                matches!(
                    entry
                        .interpret(StatusCode::OK, r#"{"code":99991663}"#)
                        .unwrap(),
                    Reply::Rejected { .. }
                ),
                matches!(entry, Refresh::ApiKey)
            );
        }
    }
}
