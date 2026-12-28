//! Wire compatibility is selected by the refresh entry, never by token contents.
use super::*;
use crate::crypto::secret_json::SecretJson;
use crate::errors::ProviderConnectionFailure;
use crate::services::{
    oauth_client_auth, provider_diagnostics, user_credentials_service::ResolvedOAuthCredentials,
};

#[derive(Clone, Copy)]
pub(crate) enum Refresh {
    ProviderToken,
    RequiredProviderToken,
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
            Refresh::ProviderToken | Refresh::RequiredProviderToken => &self.data.0,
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

    pub(crate) async fn send(
        self,
        request: reqwest::RequestBuilder,
    ) -> AppResult<(reqwest::StatusCode, Zeroizing<String>)> {
        let failure = |err: reqwest::Error, detail: &str| {
            if matches!(self, Self::RequiredProviderToken) && !err.is_builder() {
                ProviderConnectionFailure::Temporary.into()
            } else {
                AppError::Internal(detail.into())
            }
        };
        let response = request
            .send()
            .await
            .map_err(|e| failure(e, "Token refresh request failed"))?;
        let status = response.status();
        let response_body = Zeroizing::new(
            response
                .text()
                .await
                .map_err(|e| failure(e, "Token refresh response could not be read"))?,
        );
        Ok((status, response_body))
    }

    pub(crate) fn interpret(self, status: reqwest::StatusCode, body: &str) -> AppResult<Reply> {
        if !status.is_success() {
            if matches!(self, Self::ApiKey)
                && (status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS)
            {
                return Ok(Reply::Transient);
            }
            let error = if matches!(self, Self::RequiredProviderToken) {
                // Only a grant refusal should persist a terminal state.
                let reason = required_failure(status, body);
                if reason != ProviderConnectionFailure::Ended {
                    return Err(reason.into());
                }
                reason.into()
            } else {
                AppError::Internal(format!("Token refresh failed with status {status}"))
            };
            return Ok(Reply::Rejected {
                diagnostic: provider_diagnostics::refresh_failure(status, body),
                error,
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

fn required_failure(status: reqwest::StatusCode, body: &str) -> ProviderConnectionFailure {
    use reqwest::StatusCode;
    if status.is_server_error()
        || matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
        )
    {
        return ProviderConnectionFailure::Temporary;
    }
    if !status.is_client_error() {
        return ProviderConnectionFailure::Unknown;
    }
    let Ok(payload) = serde_json::from_str::<SecretJson>(body) else {
        return ProviderConnectionFailure::Unknown;
    };
    let Some(object) = payload.0.as_object() else {
        return ProviderConnectionFailure::Unknown;
    };
    // Some token endpoints send only a JSON status and message. Never use
    // the message as evidence. An unfamiliar OAuth code remains inconclusive.
    let code = object
        .get("error")
        .and_then(serde_json::Value::as_str)
        .filter(|code| !code.trim().is_empty())
        .map(|code| provider_diagnostics::oauth_code(code).code);
    match code {
        Some("invalid_grant") => ProviderConnectionFailure::Ended,
        Some("temporarily_unavailable" | "server_error") => ProviderConnectionFailure::Temporary,
        None if matches!(
            status,
            StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) =>
        {
            ProviderConnectionFailure::Ended
        }
        _ => ProviderConnectionFailure::Unknown,
    }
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
    fn required_provider_connection_uses_only_status_and_oauth_error_codes() {
        use ProviderConnectionFailure::*;
        let invalid_grant = r#"{"error":"invalid_grant"}"#;
        let refusal = r#"{"status":400,"message":"Invalid refresh token"}"#;
        for (status, body, expected) in [
            (503, invalid_grant, Temporary),
            (429, invalid_grant, Temporary),
            (408, invalid_grant, Temporary),
            (400, r#"{"error":"temporarily_unavailable"}"#, Temporary),
            (403, r#"{"error":"server_error"}"#, Temporary),
            (400, invalid_grant, Ended),
            (401, invalid_grant, Ended),
            (403, invalid_grant, Ended),
            (422, invalid_grant, Ended),
            (302, invalid_grant, Unknown),
            (400, refusal, Ended),
            (401, r#"{"message":"other"}"#, Ended),
            (403, "{}", Ended),
            (400, r#"{"error":null}"#, Ended),
            (401, r#"{"error":""}"#, Ended),
            (404, refusal, Unknown),
            (
                400,
                r#"{"error":"invalid_client","error_description":"invalid_grant"}"#,
                Unknown,
            ),
            (401, r#"{"error":"unauthorized_client"}"#, Unknown),
            (403, r#"{"error":"invalid_request"}"#, Unknown),
            (400, r#"{"error":"invalid_scope"}"#, Unknown),
            (400, r#"{"error":"unsupported_grant_type"}"#, Unknown),
            (401, r#"{"error":"unrecognized"}"#, Unknown),
            (400, "<html>invalid_grant</html>", Unknown),
            (401, "", Unknown),
            (403, "{", Unknown),
            (400, "[]", Unknown),
            (401, r#""invalid_grant""#, Unknown),
            (403, "null", Unknown),
        ] {
            let result = Refresh::RequiredProviderToken
                .interpret(StatusCode::from_u16(status).unwrap(), body);
            match result {
                Ok(Reply::Rejected {
                    error: AppError::ProviderConnection { reason: Ended, .. },
                    ..
                }) => assert_eq!(expected, Ended),
                Err(AppError::ProviderConnection { reason, .. }) => {
                    assert_ne!(expected, Ended);
                    assert_eq!(reason, expected);
                }
                _ => panic!("unexpected refresh outcome for {status}"),
            }
        }
    }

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
