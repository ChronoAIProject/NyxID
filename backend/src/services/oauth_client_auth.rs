//! One closed client-auth parser shared by OAuth exchanges and lifecycle calls.
use super::{oauth_flow, user_credentials_service::ResolvedOAuthCredentials};
use crate::{
    errors::{AppError, AppResult},
    models::provider_config::ProviderConfig,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClientAuthMethod {
    SecretPost,
    SecretBasic,
    PrivateKeyJwt,
}
impl ClientAuthMethod {
    pub(crate) fn parse(value: &str) -> AppResult<Self> {
        match value {
            "client_secret_post" => Ok(Self::SecretPost),
            "client_secret_basic" => Ok(Self::SecretBasic),
            "private_key_jwt" => Ok(Self::PrivateKeyJwt),
            _ => Err(AppError::ValidationError(
                "Unsupported OAuth client authentication method".into(),
            )),
        }
    }
    pub(crate) fn append(
        self,
        provider: &ProviderConfig,
        creds: &ResolvedOAuthCredentials,
        params: &mut Vec<(String, String)>,
    ) -> AppResult<()> {
        match self {
            Self::SecretBasic => {}
            Self::SecretPost => {
                params.push(oauth_flow::client_id_form_field(provider, &creds.client_id));
                if let Some(secret) = &creds.client_secret {
                    params.push(("client_secret".into(), secret.to_string()));
                }
            }
            Self::PrivateKeyJwt => {
                super::apex_oauth_service::validate_method(provider)?;
                if !super::user_credentials_service::provider_has_admin_oauth_credentials(provider)
                {
                    return Err(super::apex_oauth_service::reconnect());
                }
                if creds.app_source != super::oauth_app_source::OAuthAppSource::Platform {
                    return Err(super::apex_oauth_service::reconnect());
                }
                let profile = provider
                    .apex_profile
                    .as_ref()
                    .ok_or_else(super::apex_oauth_service::reconnect)?;
                let pem = creds
                    .signing_key
                    .as_ref()
                    .ok_or_else(super::apex_oauth_service::reconnect)?;
                let now = chrono::Utc::now().timestamp();
                let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES256);
                header.kid = Some(profile.signing_kid.clone());
                let claims = serde_json::json!({"iss":creds.client_id.as_str(),"sub":creds.client_id.as_str(),"aud":profile.assertion_audience.as_deref().ok_or_else(super::apex_oauth_service::reconnect)?,"iat":now,"exp":now + profile.assertion_lifetime_secs,"jti":uuid::Uuid::new_v4().to_string()});
                let key = jsonwebtoken::EncodingKey::from_ec_pem(pem.as_bytes())
                    .map_err(|_| AppError::Internal("APEX signing key is unavailable".into()))?;
                let assertion = jsonwebtoken::encode(&header, &claims, &key).map_err(|_| {
                    AppError::Internal("APEX client assertion could not be signed".into())
                })?;
                params.push(("client_id".into(), creds.client_id.to_string()));
                params.push((
                    "client_assertion_type".into(),
                    "urn:ietf:params:oauth:client-assertion-type:jwt-bearer".into(),
                ));
                params.push(("client_assertion".into(), assertion));
            }
        }
        Ok(())
    }
    pub(crate) fn apply(
        self,
        provider: &ProviderConfig,
        creds: &ResolvedOAuthCredentials,
        request: reqwest::RequestBuilder,
    ) -> AppResult<reqwest::RequestBuilder> {
        if self == Self::SecretBasic {
            let (username, password) = oauth_flow::token_basic_auth_credentials(
                provider,
                &creds.client_id,
                creds.client_secret.as_ref().map(|s| s.as_str()),
            )?;
            Ok(request.basic_auth(username, password))
        } else {
            Ok(request)
        }
    }
}

pub(crate) fn token_request(
    provider: &ProviderConfig,
    creds: &ResolvedOAuthCredentials,
    url: &str,
    params: &[(String, String)],
) -> AppResult<reqwest::RequestBuilder> {
    let method = ClientAuthMethod::parse(&provider.token_endpoint_auth_method)?;
    let mut params = zeroize::Zeroizing::new(params.to_vec());
    method.append(provider, creds, &mut params)?;
    method.apply(
        provider,
        creds,
        oauth_flow::token_request(provider, url, &params)?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::{self, doc};
    #[test]
    fn existing_secret_auth_wire_shapes_and_unknown_method() {
        let mut provider:ProviderConfig=bson::from_document(doc!{"_id":"fixture","slug":"fixture","name":"Fixture","provider_type":"oauth2","is_active":true,"created_by":"fixture","created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).unwrap();
        let creds = ResolvedOAuthCredentials {
            signing_key: None,
            app_source: super::super::oauth_app_source::OAuthAppSource::Platform,
            client_id: "fixture-client".to_owned().into(),
            client_secret: Some("fixture-secret".to_owned().into()),
            credential_user_id: None,
        };
        for method in ["client_secret_post", "client_secret_basic"] {
            provider.token_endpoint_auth_method = method.into();
            let request = token_request(
                &provider,
                &creds,
                "https://fixture.example/token",
                &[
                    ("grant_type".into(), "authorization_code".into()),
                    ("code".into(), "fixture-code".into()),
                ],
            )
            .unwrap()
            .build()
            .unwrap();
            let body = std::str::from_utf8(request.body().unwrap().as_bytes().unwrap()).unwrap();
            let params = url::form_urlencoded::parse(body.as_bytes())
                .into_owned()
                .collect::<std::collections::HashMap<_, _>>();
            assert!(
                params
                    .get("grant_type")
                    .is_some_and(|v| v == "authorization_code")
            );
            if method == "client_secret_post" {
                assert!(
                    params
                        .get("client_id")
                        .is_some_and(|v| v == "fixture-client")
                );
                assert!(
                    params
                        .get("client_secret")
                        .is_some_and(|v| v == "fixture-secret")
                );
                assert!(!request.headers().contains_key("authorization"));
            } else {
                assert!(request.headers().contains_key("authorization"));
                assert!(!params.contains_key("client_id"));
                assert!(!params.contains_key("client_secret"));
            }
        }
        provider.token_endpoint_auth_method = "unknown".into();
        assert!(token_request(&provider, &creds, "https://fixture.example/token", &[]).is_err());
        provider.token_endpoint_auth_method = "private_key_jwt".into();
        assert!(token_request(&provider, &creds, "https://fixture.example/token", &[]).is_err());
    }
}
