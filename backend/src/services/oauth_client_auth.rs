//! One closed client-auth parser shared by OAuth exchanges and lifecycle calls.
use super::{oauth_flow, user_credentials_service::ResolvedOAuthCredentials};
use crate::{
    errors::{AppError, AppResult},
    models::provider_config::ProviderConfig,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AuthPurpose {
    Token,
    Revocation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClientAuthMethod {
    SecretPost,
    SecretBasic,
    PublicNone,
    PrivateKeyJwt,
}
impl ClientAuthMethod {
    pub(crate) fn parse(value: &str) -> AppResult<Self> {
        match value {
            "client_secret_post" => Ok(Self::SecretPost),
            "client_secret_basic" => Ok(Self::SecretBasic),
            "none" => Ok(Self::PublicNone),
            "private_key_jwt" => Ok(Self::PrivateKeyJwt),
            _ => Err(AppError::ValidationError(
                "Unsupported OAuth client authentication method".into(),
            )),
        }
    }
    pub(crate) fn validate_configuration(
        self,
        provider_type: &str,
        supports_pkce: bool,
        has_secret: bool,
    ) -> AppResult<()> {
        match self {
            Self::SecretPost | Self::SecretBasic => Ok(()),
            Self::PublicNone if provider_type == "oauth2" && supports_pkce && !has_secret => Ok(()),
            Self::PublicNone => Err(AppError::ValidationError(
                "Public OAuth clients require oauth2, PKCE and no client secret".into(),
            )),
            // Provider updates additionally enforce the APEX contract through
            // configure_update; every signed request enforces validate_method.
            Self::PrivateKeyJwt if provider_type == "oauth2" && supports_pkce && !has_secret => {
                Ok(())
            }
            Self::PrivateKeyJwt => Err(AppError::ValidationError(
                "Signed OAuth clients require oauth2, PKCE and no client secret".into(),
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
            Self::PublicNone => {
                self.validate_configuration(
                    &provider.provider_type,
                    provider.supports_pkce,
                    provider.client_secret_encrypted.is_some(),
                )?;
                params.push(oauth_flow::client_id_form_field(provider, &creds.client_id));
            }
            Self::SecretPost => {
                params.push(oauth_flow::client_id_form_field(provider, &creds.client_id));
                if let Some(secret) = &creds.client_secret {
                    params.push(("client_secret".into(), secret.to_string()));
                }
            }
            Self::PrivateKeyJwt => {
                let config = provider.client_assertion.as_ref().ok_or_else(|| {
                    AppError::ValidationError("Client assertion is not configured".into())
                })?;
                super::client_assertion_service::validate(config)?;
                let pem = creds.signing_key.as_ref().ok_or_else(|| {
                    AppError::CredentialUnavailable("Client signing identity is unavailable".into())
                })?;
                let now = chrono::Utc::now().timestamp();
                let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES256);
                header.kid = Some(config.signing_kid.clone());
                let claims = serde_json::json!({"iss":creds.client_id.as_str(),"sub":creds.client_id.as_str(),"aud":config.audience.as_deref().ok_or_else(|| AppError::CredentialUnavailable("Client signing identity is unavailable".into()))?,"iat":now,"exp":now + config.lifetime_secs,"jti":uuid::Uuid::new_v4().to_string()});
                let key = jsonwebtoken::EncodingKey::from_ec_pem(pem.as_bytes())
                    .map_err(|_| AppError::Internal("Client signing key is unavailable".into()))?;
                let assertion = jsonwebtoken::encode(&header, &claims, &key).map_err(|_| {
                    AppError::Internal("Client assertion could not be signed".into())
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
        purpose: AuthPurpose,
    ) -> AppResult<reqwest::RequestBuilder> {
        if self == Self::SecretBasic {
            let (username, password) = match purpose {
                AuthPurpose::Token => oauth_flow::token_basic_auth_credentials(
                    provider,
                    &creds.client_id,
                    creds.client_secret.as_ref().map(|s| s.as_str()),
                )?,
                AuthPurpose::Revocation => (
                    creds.client_id.as_str(),
                    creds.client_secret.as_ref().map(|s| s.as_str()),
                ),
            };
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
    token_request_with_trailing_params(provider, creds, url, params, &[])
}

/// Code exchange puts PKCE after client authentication, preserving the ordinary
/// provider form body. Refresh callers keep their existing parameter order.
pub(crate) fn token_request_with_trailing_params(
    provider: &ProviderConfig,
    creds: &ResolvedOAuthCredentials,
    url: &str,
    params: &[(String, String)],
    trailing: &[(String, String)],
) -> AppResult<reqwest::RequestBuilder> {
    // Protocol eligibility is separate from the reusable ES256 signer.
    super::apex_oauth_service::validate_method(provider)?;
    if provider.apex_profile.is_some()
        && (!provider.is_active || !super::client_assertion_service::https_url(url))
    {
        return Err(AppError::CredentialUnavailable(
            "OAuth application is unavailable".into(),
        ));
    }
    let method = ClientAuthMethod::parse(&provider.token_endpoint_auth_method)?;
    let mut params = zeroize::Zeroizing::new(params.to_vec());
    method.append(provider, creds, &mut params)?;
    params.extend_from_slice(trailing);
    method.apply(
        provider,
        creds,
        oauth_flow::token_request(provider, url, &params)?,
        AuthPurpose::Token,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::{self, doc};
    #[test]
    fn reusable_es256_signer_uses_generic_settings_and_contract_gate_stays_closed() {
        use p256::pkcs8::{EncodePrivateKey, LineEnding};
        let key = p256::SecretKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
        let pem = key.to_pkcs8_pem(LineEnding::LF).unwrap();
        let jwk = super::super::client_assertion_service::public_jwk(&key);
        let kid = jwk["kid"].as_str().unwrap();
        let mut provider:ProviderConfig=bson::from_document(doc!{"_id":"fixture","slug":"fixture","name":"Fixture","provider_type":"oauth2","is_active":true,"created_by":"fixture","created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).unwrap();
        provider.client_assertion = Some(
            serde_json::from_value(
                serde_json::json!({"audience":"https://fixture.example/token","signing_kid":kid}),
            )
            .unwrap(),
        );
        provider.token_endpoint_auth_method = "private_key_jwt".into();
        let creds = ResolvedOAuthCredentials {
            signing_key: Some(pem.to_string().into()),
            app_source: super::super::oauth_app_source::OAuthAppSource::Platform,
            client_id: "fixture-client".to_owned().into(),
            client_secret: None,
            credential_user_id: None,
        };
        let mut params = Vec::new();
        ClientAuthMethod::PrivateKeyJwt
            .append(&provider, &creds, &mut params)
            .unwrap();
        let assertion = params
            .iter()
            .find(|(name, _)| name == "client_assertion")
            .unwrap()
            .1
            .as_str();
        assert_eq!(
            jsonwebtoken::decode_header(assertion)
                .unwrap()
                .kid
                .as_deref(),
            Some(kid)
        );
        let public: jsonwebtoken::jwk::Jwk = serde_json::from_value(jwk).unwrap();
        let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::ES256);
        validation.set_audience(&["https://fixture.example/token"]);
        validation.set_issuer(&["fixture-client"]);
        let claims = jsonwebtoken::decode::<serde_json::Value>(
            assertion,
            &jsonwebtoken::DecodingKey::from_jwk(&public).unwrap(),
            &validation,
        )
        .unwrap()
        .claims;
        assert_eq!(claims["sub"], "fixture-client");
        assert_eq!(
            claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(),
            120
        );
        assert_eq!(
            uuid::Uuid::parse_str(claims["jti"].as_str().unwrap())
                .unwrap()
                .get_version_num(),
            4
        );
        // No non-APEX contract has been enabled; normal execution refuses this config.
        assert!(token_request(&provider, &creds, "https://fixture.example/token", &[]).is_err());
        for value in [0, 301] {
            provider.client_assertion.as_mut().unwrap().lifetime_secs = value;
            assert!(
                ClientAuthMethod::PrivateKeyJwt
                    .append(&provider, &creds, &mut Vec::new())
                    .is_err()
            );
        }
    }

    #[test]
    fn public_none_uses_the_shared_builder_without_sending_any_secret() {
        use mongodb::bson::{self, doc};
        let mut provider: ProviderConfig = bson::from_document(doc! {
            "_id":"public-fixture","slug":"public-fixture","name":"Public fixture",
            "provider_type":"oauth2","credential_mode":"admin","supports_pkce":true,
            "token_endpoint_auth_method":"none","is_active":true,
            "created_by":"fixture","created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()
        }).unwrap();
        let creds = ResolvedOAuthCredentials {
            client_id: "fake-public-client".to_owned().into(),
            client_secret: Some("fake-must-not-be-sent".to_owned().into()),
            signing_key: None,
            app_source: super::super::oauth_app_source::OAuthAppSource::Platform,
            credential_user_id: None,
        };
        let request = token_request_with_trailing_params(
            &provider,
            &creds,
            "https://fixture.example/token",
            &[("grant_type".into(), "authorization_code".into())],
            &[("code_verifier".into(), "fake-verifier".into())],
        )
        .unwrap()
        .build()
        .unwrap();
        assert!(
            !request
                .headers()
                .contains_key(reqwest::header::AUTHORIZATION)
        );
        let fields: std::collections::HashMap<_, _> =
            url::form_urlencoded::parse(request.body().unwrap().as_bytes().unwrap())
                .into_owned()
                .collect();
        assert_eq!(fields["client_id"], "fake-public-client");
        assert_eq!(fields["code_verifier"], "fake-verifier");
        assert!(!fields.contains_key("client_secret"));
        provider.supports_pkce = false;
        assert!(token_request(&provider, &creds, "https://fixture.example/token", &[]).is_err());
    }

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
